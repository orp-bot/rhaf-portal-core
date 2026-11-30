use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use pingora_core::server::ShutdownWatch;
use pingora_core::services::background::BackgroundService;
use tokio::time::Instant;
use tracing::span::{Attributes, Id, Record};
use tracing::{Dispatch, Event, Metadata, Subscriber};
use wanaku_infra::credentials::{CredentialAuditSink, CredentialBroker};
use wanaku_infra::mcp_client::McpClientError;
use wanaku_infra::registry::{ForwardDiscoveryRequest, RuntimeRegistry};
use wanaku_server::management::{apply_forward_update, prepare_forward_update};
use wanaku_types::credentials::{CredentialBinding, CredentialPurpose};
use wanaku_types::persistence::RegistrySnapshot;
use wanaku_types::registry::{BindingRegistry, ForwardEntry, ForwardRegistry};

use rhaf_portal_core::lifecycle::{Lifecycle, validate_refresh};

const PUBLICATION_TARGET: &str = "wanaku_server::management::handlers";
const MAX_RETRY_MULTIPLIER: u32 = 32;
const DISCOVERY_URL: &str = "[redacted]";
const CREDENTIAL_REDACTION: &str = "<redacted>";

type BindingSnapshot = HashMap<String, Option<CredentialBinding>>;

pub struct Reconnect {
    pub lifecycle: Lifecycle,
    pub broker: Arc<CredentialBroker>,
    pub audit_sink: Arc<dyn CredentialAuditSink>,
    pub interval: Duration,
}

struct Retry {
    forward: ForwardEntry,
    bindings: BindingSnapshot,
    schedule: Schedule,
}

enum Schedule {
    Paused,
    Backoff { finished: Instant, multiplier: u32 },
}

impl Retry {
    const fn paused(forward: ForwardEntry, bindings: BindingSnapshot) -> Self {
        Self {
            forward,
            bindings,
            schedule: Schedule::Paused,
        }
    }

    fn matches(&self, forward: &ForwardEntry, bindings: &BindingSnapshot) -> bool {
        self.forward.address == forward.address
            && self.forward.namespace == forward.namespace
            && self.forward.labels == forward.labels
            && self.forward.credential_bindings == forward.credential_bindings
            && self.bindings == *bindings
    }

    fn ready(&self, now: Instant, interval: Duration) -> bool {
        match self.schedule {
            Schedule::Paused => false,
            Schedule::Backoff {
                finished,
                multiplier,
            } => now.duration_since(finished) >= interval.saturating_mul(multiplier),
        }
    }
}

fn auth_failure(forward: &ForwardEntry) -> bool {
    let Some(message) = forward.status_message.as_deref() else {
        return false;
    };
    // Wanaku publishes only the redacted display message. Match its complete
    // auth diagnostics so unrelated errors mentioning an HTTP code still retry.
    let required = McpClientError::AuthRequired {
        url: DISCOVERY_URL.to_owned(),
    }
    .to_string();
    let scope = McpClientError::InsufficientScope {
        url: DISCOVERY_URL.to_owned(),
    }
    .to_string();
    if forward.binding_for(CredentialPurpose::Discovery).is_none() {
        return message == scope
            || message == required
            || message.strip_prefix(&required)
                == Some(". Add a credential binding for discovery to this forward in wanaku.yaml");
    }
    (matches_diagnostic(message, &scope) || matches_diagnostic(message, &required))
        && !ambiguous_diagnostic(message)
}

fn ambiguous_diagnostic(message: &str) -> bool {
    message.contains(CREDENTIAL_REDACTION)
        && [
            McpClientError::Connection {
                url: DISCOVERY_URL.to_owned(),
                message: "MCP handshake failed".to_owned(),
            },
            McpClientError::Timeout {
                url: DISCOVERY_URL.to_owned(),
            },
        ]
        .iter()
        .any(|error| matches_diagnostic(message, &error.to_string()))
}

fn matches_diagnostic(message: &str, expected: &str) -> bool {
    let Some((prefix, rest)) = message.split_once(CREDENTIAL_REDACTION) else {
        return message == expected;
    };
    // A resolved credential can coincide with part of the diagnostic. Require
    // a visible portion of it, and match everything except the redacted spans.
    if prefix.is_empty() && rest.is_empty() {
        return false;
    }
    let Some(mut remaining) = expected.strip_prefix(prefix) else {
        return false;
    };
    let mut literals = rest.split(CREDENTIAL_REDACTION).peekable();
    while let Some(literal) = literals.next() {
        let Some(gap) = remaining.get(1..) else {
            return false;
        };
        if literals.peek().is_none() {
            return gap.ends_with(literal);
        }
        let Some((_, tail)) = gap.split_once(literal) else {
            return false;
        };
        remaining = tail;
    }
    false
}

pub fn invalidate_stale_auth_failures(
    registry: &RuntimeRegistry,
    snapshot: &RegistrySnapshot,
    bootstrap: Option<&serde_yaml::Value>,
) {
    let Some(config) = bootstrap else {
        return;
    };
    let saved = snapshot
        .bindings
        .iter()
        .map(|binding| (&binding.id, binding))
        .collect::<HashMap<_, _>>();
    for forward in snapshot
        .forwards
        .iter()
        .filter(|forward| !forward.available && auth_failure(forward))
    {
        let binding_changed = forward
            .credential_bindings
            .values()
            .any(|id| registry.get_binding(id).as_ref() != saved.get(id).copied());
        if !binding_changed || discovered_at_startup(config, &forward.name) {
            continue;
        }
        // A retained forward was not rediscovered by Wanaku at startup.
        registry.update_forward_if(
            &forward.name,
            |entry| !entry.available && entry.status_message == forward.status_message,
            |entry| entry.status_message = None,
        );
    }
}

fn discovered_at_startup(config: &serde_yaml::Value, name: &str) -> bool {
    config
        .get("forwards")
        .and_then(serde_yaml::Value::as_sequence)
        .is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry.get("name").and_then(serde_yaml::Value::as_str) == Some(name))
        })
}

fn referenced_bindings(registry: &RuntimeRegistry, forward: &ForwardEntry) -> BindingSnapshot {
    forward
        .credential_bindings
        .values()
        .map(|id| (id.clone(), registry.get_binding(id)))
        .collect()
}

fn begin_refresh(
    registry: &RuntimeRegistry,
    name: &str,
) -> Option<(ForwardDiscoveryRequest, BindingSnapshot)> {
    let request = registry.begin_forward_refresh(name)?;
    let target = request.target();
    if target.available || validate_refresh(registry, target).is_err() {
        return None;
    }
    let bindings = referenced_bindings(registry, target);
    Some((request, bindings))
}

impl Reconnect {
    async fn refresh_unavailable(&self, retries: &mut HashMap<String, Retry>) {
        let forwards = self.lifecycle.commit(ForwardRegistry::list_forwards).await;
        let mut next = HashMap::new();
        for forward in forwards.into_iter().filter(|forward| !forward.available) {
            let previous = retries.remove(&forward.name);
            if let Some(retry) = Box::pin(self.refresh(&forward.name, previous)).await {
                next.insert(forward.name, retry);
            }
        }
        *retries = next;
    }

    async fn refresh(&self, name: &str, previous: Option<Retry>) -> Option<Retry> {
        let (request, bindings) = self
            .lifecycle
            .commit(|registry| begin_refresh(registry, name))
            .await?;
        let target = request.target();
        let same_configuration = previous
            .as_ref()
            .is_none_or(|retry| retry.matches(target, &bindings));
        let unchanged = previous.as_ref().filter(|retry| {
            same_configuration && retry.forward.status_message == target.status_message
        });
        if let Some(retry) = unchanged
            && !retry.ready(Instant::now(), self.interval)
        {
            return previous;
        }
        // Adopt an auth failure that startup or management already logged.
        if same_configuration && auth_failure(target) {
            return Some(Retry::paused(target.clone(), bindings));
        }

        let Some(forward) = Box::pin(self.probe(request, same_configuration)).await else {
            return previous;
        };
        (!forward.available).then(|| Retry {
            schedule: next_schedule(&forward, unchanged),
            forward,
            bindings,
        })
    }

    async fn probe(
        &self,
        request: ForwardDiscoveryRequest,
        same_configuration: bool,
    ) -> Option<ForwardEntry> {
        let target = Box::new(request.target().clone());
        let prepared =
            prepare_forward_update(&self.broker, Some(self.audit_sink.as_ref()), request).await;
        let _commit = self.lifecycle.commit_guard().await;
        let registry = self.lifecycle.registry();
        validate_refresh(registry, &target).ok()?;
        let filter = Dispatch::new(PublicationLogs(Dispatch::default()));
        let published =
            tracing::dispatcher::with_default(&filter, || apply_forward_update(registry, prepared))
                .ok()?;
        let repeated =
            same_configuration && target.status_message == published.forward.status_message;
        log_status(&published.forward, repeated);
        Some(published.forward)
    }
}

fn next_schedule(forward: &ForwardEntry, previous: Option<&Retry>) -> Schedule {
    if auth_failure(forward) {
        return Schedule::Paused;
    }
    let multiplier = match previous.map(|retry| &retry.schedule) {
        Some(Schedule::Backoff { multiplier, .. }) => (multiplier * 2).min(MAX_RETRY_MULTIPLIER),
        _ => 2,
    };
    Schedule::Backoff {
        finished: Instant::now(),
        multiplier,
    }
}

fn log_status(forward: &ForwardEntry, repeated: bool) {
    let Some(message) = &forward.status_message else {
        return;
    };
    let name = &forward.name;
    if repeated && !forward.available {
        tracing::debug!(target: PUBLICATION_TARGET, forward = %name, %message, "published forward with status message");
    } else {
        tracing::warn!(target: PUBLICATION_TARGET, forward = %name, %message, "published forward with status message");
    }
}

// Apply emits its status WARN before returning the published update. Defer
// that event to the caller, while forwarding other events (e.g. persistence
// warnings) to the active subscriber. This scope only wraps synchronous apply.
struct PublicationLogs(Dispatch);

impl Subscriber for PublicationLogs {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() != PUBLICATION_TARGET && self.0.enabled(metadata)
    }

    fn register_callsite(
        &self,
        metadata: &'static Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        if metadata.target() == PUBLICATION_TARGET {
            tracing::subscriber::Interest::never()
        } else {
            self.0.register_callsite(metadata)
        }
    }

    fn event(&self, event: &Event<'_>) {
        if event.metadata().target() != PUBLICATION_TARGET {
            self.0.event(event);
        }
    }

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        self.0.new_span(attrs)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        self.0.record(span, values);
    }

    fn record_follows_from(&self, span: &Id, follows: &Id) {
        self.0.record_follows_from(span, follows);
    }

    fn enter(&self, span: &Id) {
        self.0.enter(span);
    }

    fn exit(&self, span: &Id) {
        self.0.exit(span);
    }
}

#[async_trait::async_trait]
impl BackgroundService for Reconnect {
    async fn start(&self, mut shutdown: ShutdownWatch) {
        let mut retries = HashMap::new();
        let mut ticker = tokio::time::interval(self.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = ticker.tick() => Box::pin(self.refresh_unavailable(&mut retries)).await,
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};
    use wanaku_infra::credentials::CredentialAuditRecord;
    use wanaku_types::credentials::ResolverRegistry;

    use super::{
        BindingRegistry, CredentialAuditSink, CredentialBinding, CredentialBroker, Duration,
        ForwardEntry, ForwardRegistry, HashMap, Instant, Lifecycle, Reconnect, RegistrySnapshot,
        Retry, RuntimeRegistry, Schedule, auth_failure, invalidate_stale_auth_failures,
        next_schedule, referenced_bindings,
    };

    struct AuditSink;

    impl CredentialAuditSink for AuditSink {
        fn record_credential_audit(&self, _record: &CredentialAuditRecord) {}
    }

    fn forward(status: &str) -> ForwardEntry {
        ForwardEntry {
            name: "remote".to_owned(),
            address: "http://127.0.0.1:1/mcp".to_owned(),
            namespace: None,
            labels: HashMap::new(),
            server_info: None,
            available: false,
            status_message: Some(status.to_owned()),
            credential_bindings: HashMap::new(),
        }
    }

    fn reconnect(registry: &RuntimeRegistry) -> Reconnect {
        Reconnect {
            lifecycle: Lifecycle::new(registry.clone()),
            broker: std::sync::Arc::new(CredentialBroker::new(ResolverRegistry::new())),
            audit_sink: std::sync::Arc::new(AuditSink),
            interval: Duration::from_secs(1),
        }
    }

    #[tokio::test]
    async fn existing_auth_failure_pauses_until_forward_changes() {
        let registry = RuntimeRegistry::new();
        let mut entry = forward(
            "MCP server at [redacted] requires authentication (HTTP 401). Add a credential binding for discovery to this forward in wanaku.yaml",
        );
        registry.register_forward(entry.clone());
        let reconnect = reconnect(&registry);
        let mut retries = HashMap::new();
        for _ in 0..2 {
            reconnect.refresh_unavailable(&mut retries).await;
            assert!(matches!(retries[&entry.name].schedule, Schedule::Paused));
            assert!(
                registry
                    .get_forward(&entry.name)
                    .is_some_and(|current| auth_failure(&current))
            );
        }
        entry.credential_bindings.insert(
            wanaku_types::credentials::CredentialPurpose::Discovery,
            "missing".to_owned(),
        );
        registry.register_forward(entry.clone());
        reconnect.refresh_unavailable(&mut retries).await;
        assert!(matches!(
            retries[&entry.name].schedule,
            Schedule::Backoff { .. }
        ));
        registry.remove_forward(&entry.name);
        reconnect.refresh_unavailable(&mut retries).await;
        assert!(retries.is_empty());
    }

    fn binding() -> Result<CredentialBinding> {
        Ok(serde_json::from_value(serde_json::json!({
            "id": "credential",
            "forwardId": "remote",
            "origin": "https://example.test",
            "mechanism": {"type": "bearer"},
            "secretRefs": ["env:TEST_TOKEN"],
            "allowedPurposes": ["invocation"]
        }))?)
    }

    #[test]
    fn binding_changes_invalidate_a_paused_retry() -> Result<()> {
        let registry = RuntimeRegistry::new();
        let mut entry = forward(
            "MCP server at [redacted] rejected the credential: insufficient <redacted> (HTTP 403)",
        );
        let binding = binding()?;
        entry.credential_bindings.insert(
            wanaku_types::credentials::CredentialPurpose::Discovery,
            binding.id.clone(),
        );
        let paused = Retry {
            bindings: referenced_bindings(&registry, &entry),
            schedule: next_schedule(&entry, None),
            forward: entry.clone(),
        };
        assert!(!paused.ready(Instant::now(), Duration::from_secs(1)));
        registry.register_binding(binding);
        assert!(!paused.matches(&entry, &referenced_bindings(&registry, &entry)));
        Ok(())
    }

    #[test]
    fn startup_binding_changes_invalidate_retained_auth_failures() -> Result<()> {
        let registry = RuntimeRegistry::new();
        let mut entry = forward("MCP server at [redacted] requires authentication (HTTP 401)");
        let binding = binding()?;
        entry.credential_bindings.insert(
            wanaku_types::credentials::CredentialPurpose::Invocation,
            binding.id.clone(),
        );
        registry.register_forward(entry.clone());
        let snapshot = RegistrySnapshot {
            forwards: vec![entry.clone()],
            ..RegistrySnapshot::default()
        };
        let config = serde_yaml::Value::default();
        invalidate_stale_auth_failures(&registry, &snapshot, Some(&config));
        assert!(
            registry
                .get_forward(&entry.name)
                .is_some_and(|current| auth_failure(&current))
        );
        registry.register_binding(binding);
        invalidate_stale_auth_failures(&registry, &snapshot, Some(&config));
        assert!(
            registry
                .get_forward(&entry.name)
                .is_some_and(|current| current.status_message.is_none())
        );
        Ok(())
    }

    #[test]
    fn transient_backoff_doubles_and_caps() -> Result<()> {
        let entry = forward("failed to connect: unexpected HTTP 401 in upstream error detail");
        let interval = Duration::from_secs(30);
        let mut retry = Retry {
            schedule: next_schedule(&entry, None),
            forward: entry,
            bindings: HashMap::new(),
        };
        for multiplier in [2, 4, 8, 16, 32, 32] {
            let finished = match retry.schedule {
                Schedule::Backoff { finished, .. } => Some(finished),
                Schedule::Paused => None,
            };
            let finished = finished.context("transient failures must remain eligible for retry")?;
            let deadline = finished + interval * multiplier;
            assert!(!retry.ready(deadline - Duration::from_millis(1), interval));
            assert!(retry.ready(deadline, interval));
            retry.schedule = next_schedule(&retry.forward, Some(&retry));
        }
        Ok(())
    }
}
