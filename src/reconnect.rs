mod discovery;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pingora_core::server::ShutdownWatch;
use pingora_core::services::background::BackgroundService;
use tokio::time::Instant;
use tracing::span::{Attributes, Id, Record};
use tracing::{Dispatch, Event, Metadata, Subscriber};
use wanaku_infra::credentials::{CredentialAuditSink, CredentialBroker};
use wanaku_infra::mcp_client::McpClientError;
use wanaku_infra::registry::{DiscoveredForward, ForwardDiscoveryRequest, RuntimeRegistry};
use wanaku_types::credentials::{CredentialBinding, CredentialPurpose};
use wanaku_types::persistence::RegistrySnapshot;
use wanaku_types::registry::{BindingRegistry, ForwardEntry, ForwardRegistry};

use self::discovery::{DiscoveryFailure, REDACTED_AUTH_PREFIX, discover};
use rhaf_portal_core::lifecycle::{Lifecycle, validate_refresh};

const PUBLICATION_TARGET: &str = "wanaku_server::management::handlers";
const MAX_RETRY_MULTIPLIER: u32 = 32;
const DISCOVERY_URL: &str = "[redacted]";
const TRANSPORT_TARGET: &str = "rmcp::transport::worker";

type BindingSnapshot = HashMap<String, Option<CredentialBinding>>;
type ProbeResult = (
    ForwardDiscoveryRequest,
    Result<DiscoveredForward, DiscoveryFailure>,
    bool,
);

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
    message.starts_with(REDACTED_AUTH_PREFIX)
        || message == scope
        || message == required
        || (forward.binding_for(CredentialPurpose::Discovery).is_none()
            && message.strip_prefix(&required)
                == Some(". Add a credential binding for discovery to this forward in wanaku.yaml"))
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
        let unchanged = previous
            .as_ref()
            .filter(|retry| retry.matches(target, &bindings));
        let same_configuration = previous.is_none() || unchanged.is_some();
        // Adopt an auth failure that startup or management already logged.
        if same_configuration && auth_failure(target) {
            return Some(Retry::paused(target.clone(), bindings));
        }
        if unchanged.is_some_and(|retry| !retry.ready(Instant::now(), self.interval)) {
            return previous;
        }

        let Some((forward, denied)) = Box::pin(self.probe(request, same_configuration)).await
        else {
            return previous;
        };
        (!forward.available).then(|| Retry {
            schedule: next_schedule(denied, unchanged),
            forward,
            bindings,
        })
    }

    async fn probe(
        &self,
        request: ForwardDiscoveryRequest,
        same_configuration: bool,
    ) -> Option<(ForwardEntry, bool)> {
        let result = Box::pin(self.discover_on_worker(request)).await?;
        let _commit = self.lifecycle.commit_guard().await;
        publish_probe(self.lifecycle.registry(), result, same_configuration)
    }

    async fn discover_on_worker(&self, request: ForwardDiscoveryRequest) -> Option<ProbeResult> {
        let broker = Arc::clone(&self.broker);
        let audit = Arc::clone(&self.audit_sink);
        let subscriber = Dispatch::default();
        // The rmcp worker is a spawned task. A thread-scoped dispatcher on a
        // current-thread runtime also covers its polls, without affecting
        // concurrent tool calls or management discovery.
        tokio::task::spawn_blocking(move || {
            discover_with_transport_logs(&broker, audit.as_ref(), request, subscriber)
        })
        .await
        .inspect_err(|error| tracing::warn!(%error, "forward discovery task failed"))
        .ok()
    }
}

fn publish_probe(
    registry: &RuntimeRegistry,
    (request, result, transport_failed): ProbeResult,
    same_configuration: bool,
) -> Option<(ForwardEntry, bool)> {
    let denied = result.as_ref().is_err_and(|failure| failure.denied);
    validate_refresh(registry, request.target()).ok()?;
    let previous_status = request.target().status_message.clone();
    let published = registry
        .publish_forward_discovery(request, result.map_err(|failure| failure.message))
        .ok()?;
    let repeated = same_configuration && previous_status == published.forward.status_message;
    log_status(&published.forward, repeated, transport_failed && !denied);
    Some((published.forward, denied))
}

fn discover_with_transport_logs(
    broker: &CredentialBroker,
    audit: &dyn CredentialAuditSink,
    request: ForwardDiscoveryRequest,
    subscriber: Dispatch,
) -> ProbeResult {
    let failed = Arc::new(AtomicBool::new(false));
    let dispatch = Dispatch::new(TransportLogs {
        parent: subscriber,
        failed: Arc::clone(&failed),
    });
    let result = tracing::dispatcher::with_default(&dispatch, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| DiscoveryFailure {
                message: "cannot create forward discovery runtime".to_owned(),
                denied: false,
            })?;
        runtime.block_on(discover(broker, audit, &request))
    });
    (request, result, failed.load(Ordering::Relaxed))
}

fn next_schedule(denied: bool, previous: Option<&Retry>) -> Schedule {
    if denied {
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

fn log_status(forward: &ForwardEntry, repeated: bool, transport_failed: bool) {
    let Some(message) = &forward.status_message else {
        return;
    };
    let name = &forward.name;
    if repeated && !forward.available {
        tracing::debug!(target: PUBLICATION_TARGET, forward = %name, %message, "published forward with status message");
    } else {
        tracing::warn!(target: PUBLICATION_TARGET, forward = %name, %message, "published forward with status message");
    }
    if transport_failed && !forward.available {
        log_transport(name, message, repeated);
    }
}

fn log_transport(name: &str, message: &str, repeated: bool) {
    if repeated {
        tracing::debug!(target: TRANSPORT_TARGET, forward = %name, %message, "forward discovery transport failed");
    } else {
        tracing::warn!(target: TRANSPORT_TARGET, forward = %name, %message, "forward discovery transport failed");
    }
}

struct TransportLogs {
    parent: Dispatch,
    failed: Arc<AtomicBool>,
}

fn is_transport_error(metadata: &Metadata<'_>) -> bool {
    metadata.is_event()
        && metadata.target() == TRANSPORT_TARGET
        && *metadata.level() == tracing::Level::ERROR
}

impl Subscriber for TransportLogs {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        is_transport_error(metadata) || self.parent.enabled(metadata)
    }

    fn register_callsite(
        &self,
        metadata: &'static Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        if is_transport_error(metadata) {
            tracing::subscriber::Interest::always()
        } else {
            self.parent.register_callsite(metadata)
        }
    }

    fn event(&self, event: &Event<'_>) {
        if is_transport_error(event.metadata()) {
            self.failed.store(true, Ordering::Relaxed);
        } else {
            self.parent.event(event);
        }
    }

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        self.parent.new_span(attrs)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        self.parent.record(span, values);
    }

    fn record_follows_from(&self, span: &Id, follows: &Id) {
        self.parent.record_follows_from(span, follows);
    }

    fn enter(&self, span: &Id) {
        self.parent.enter(span);
    }

    fn exit(&self, span: &Id) {
        self.parent.exit(span);
    }

    fn clone_span(&self, span: &Id) -> Id {
        self.parent.clone_span(span)
    }

    fn try_close(&self, span: Id) -> bool {
        self.parent.try_close(span)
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
            schedule: next_schedule(true, None),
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
            schedule: next_schedule(false, None),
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
            retry.schedule = next_schedule(false, Some(&retry));
        }
        Ok(())
    }

    #[tokio::test]
    async fn alternating_transient_status_keeps_exponential_backoff() -> Result<()> {
        let registry = RuntimeRegistry::new();
        let mut entry = forward("first");
        let name = entry.name.clone();
        entry.credential_bindings.insert(
            wanaku_types::credentials::CredentialPurpose::Discovery,
            "missing".to_owned(),
        );
        registry.register_forward(entry);
        let reconnect = reconnect(&registry);
        let mut retry = None;
        for (message, expected) in [("first", 2), ("second", 4), ("first", 8)] {
            registry.update_forward_if(
                &name,
                |_| true,
                |entry| {
                    entry.status_message = Some(message.to_owned());
                },
            );
            let mut current = reconnect
                .refresh(&name, retry)
                .await
                .context("retry missing")?;
            assert_eq!(make_retry_due(&mut current, reconnect.interval)?, expected);
            retry = Some(current);
        }
        Ok(())
    }

    fn make_retry_due(retry: &mut Retry, interval: Duration) -> Result<u32> {
        match &mut retry.schedule {
            Schedule::Backoff {
                finished,
                multiplier,
            } => {
                *finished -= interval * *multiplier;
                Ok(*multiplier)
            }
            Schedule::Paused => anyhow::bail!("transient failure paused discovery"),
        }
    }
}
