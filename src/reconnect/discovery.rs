// The capability conversion follows Wanaku's management discovery path. Its
// prepared update only exposes a display string for failures, so reconnect
// prepares the same inventory here while retaining the typed denial.
mod transport;

use std::collections::HashMap;

use tracing::{info, warn};
use wanaku_infra::credentials::{
    CredentialAuditSink, CredentialBroker, CredentialRedactor, DiscoveryCredentialError,
    DiscoveryExchange, resolve_discovery_headers,
};
use wanaku_infra::mcp_client::{ForwardDiscovery, Listing, McpClientError};
use wanaku_infra::registry::{DiscoveredForward, ForwardCapabilities, ForwardDiscoveryRequest};
use wanaku_types::credentials::CredentialPurpose;
use wanaku_types::registry::{
    ForwardEntry, MCP_FORWARD_TYPE, McpServerInfo, PromptEntry, ResourceEntry,
    ToolDefinitionMetadata, ToolEntry,
};
use wanaku_types::wasm::HostErrorKind;

pub(super) const REDACTED_AUTH_PREFIX: &str = "Forward discovery denied: ";

pub(crate) struct DiscoveryFailure {
    pub message: String,
    pub denied: bool,
}

impl DiscoveryFailure {
    const fn transient(message: String) -> Self {
        Self {
            message,
            denied: false,
        }
    }
}

pub(crate) async fn discover(
    broker: &CredentialBroker,
    audit_sink: Option<&dyn CredentialAuditSink>,
    request: &ForwardDiscoveryRequest,
) -> Result<DiscoveredForward, DiscoveryFailure> {
    let forward = request.target();
    if request
        .previous()
        .is_some_and(|previous| previous.address != forward.address)
    {
        broker.cache().invalidate_forward(forward.forward_id());
    }
    let DiscoveryExchange { headers, redactor } =
        resolve_discovery_headers(broker, request.registry(), forward, audit_sink)
            .await
            .map_err(credential_failure)?;
    let discovery = transport::discover_forward(&forward.address, headers)
        .await
        .map_err(|error| discovery_failure(forward, &redactor, &error))?;
    prepare_from_discovery(forward, redact_discovery(&redactor, discovery))
        .map_err(DiscoveryFailure::transient)
}

fn credential_failure(error: DiscoveryCredentialError) -> DiscoveryFailure {
    let detail = match error {
        DiscoveryCredentialError::Brokerage(error) => error.kind.reason_code(),
        _ => error.to_string(),
    };
    DiscoveryFailure::transient(format!("discovery credential brokerage failed: {detail}"))
}

fn discovery_failure(
    forward: &ForwardEntry,
    redactor: &CredentialRedactor,
    error: &McpClientError,
) -> DiscoveryFailure {
    let denied = matches!(error.host_kind(), HostErrorKind::Denied);
    let diagnostic = error.to_string();
    let mut message = redactor.redact(&diagnostic);
    if denied && message != diagnostic {
        // Keep the failure kind in the published status if redaction removes
        // the diagnostic used when Core reconstructs retries after startup.
        message.insert_str(0, REDACTED_AUTH_PREFIX);
    }
    if matches!(error, McpClientError::AuthRequired { .. })
        && forward.binding_for(CredentialPurpose::Discovery).is_none()
    {
        message.push_str(". Add a credential binding for discovery to this forward in wanaku.yaml");
    }
    DiscoveryFailure { message, denied }
}

fn redact_discovery(
    redactor: &CredentialRedactor,
    discovery: ForwardDiscovery,
) -> ForwardDiscovery {
    if redactor.is_empty() {
        return discovery;
    }
    ForwardDiscovery {
        server_info: discovery
            .server_info
            .map(|info| redact_server_info(redactor, info)),
        tools: redact_listing(redactor, discovery.tools),
        resources: redact_listing(redactor, discovery.resources),
        resource_templates: redact_listing(redactor, discovery.resource_templates),
        prompts: redact_listing(redactor, discovery.prompts),
    }
}

fn redact_listing(redactor: &CredentialRedactor, listing: Listing) -> Listing {
    match listing {
        Listing::Complete(items) => Listing::Complete(redactor.redact_json_each(&items)),
        Listing::Unsupported => Listing::Unsupported,
        Listing::Incomplete(reason) => Listing::Incomplete(redactor.redact(&reason)),
    }
}

/// Redact the fields of a discovered server identity.
///
/// The upstream controls every field it returns. `capabilities` uses a fixed
/// vocabulary and is unlikely to carry a secret, but `extensions` holds arbitrary
/// upstream-chosen keys, so both lists are redacted for consistency with the rest
/// of the discovery response. Redaction is a no-op on values that hold no secret.
fn redact_server_info(redactor: &CredentialRedactor, info: McpServerInfo) -> McpServerInfo {
    McpServerInfo {
        server_name: redactor.redact(&info.server_name),
        version: redactor.redact(&info.version),
        description: info.description.map(|s| redactor.redact(&s)),
        website_url: info.website_url.map(|s| redactor.redact(&s)),
        capabilities: info
            .capabilities
            .iter()
            .map(|s| redactor.redact(s))
            .collect(),
        extensions: info.extensions.iter().map(|s| redactor.redact(s)).collect(),
        instructions: info.instructions.map(|s| redactor.redact(&s)),
    }
}

fn prepare_from_discovery(
    forward: &ForwardEntry,
    discovery: ForwardDiscovery,
) -> Result<DiscoveredForward, String> {
    let (tools, resources, templates, prompts) = match (
        listing_items(discovery.tools),
        listing_items(discovery.resources),
        listing_items(discovery.resource_templates),
        listing_items(discovery.prompts),
    ) {
        (Ok(tools), Ok(resources), Ok(templates), Ok(prompts)) => {
            (tools, resources, templates, prompts)
        }
        (Err(reason), ..) | (_, Err(reason), ..) | (_, _, Err(reason), _) | (.., Err(reason)) => {
            return Err(format!("forward discovery incomplete: {reason}"));
        }
    };

    Ok(DiscoveredForward {
        server_info: discovery.server_info,
        capabilities: ForwardCapabilities {
            tools: tool_entries(forward, &tools),
            resources: resource_entries(forward, &resources, &templates),
            prompts: prompt_entries(forward, &prompts),
        },
    })
}

fn listing_items(listing: Listing) -> Result<Vec<serde_json::Value>, String> {
    match listing {
        Listing::Complete(items) => Ok(items),
        Listing::Unsupported => Ok(Vec::new()),
        Listing::Incomplete(reason) => Err(reason),
    }
}

fn forward_namespace(forward: &ForwardEntry) -> String {
    forward
        .namespace
        .as_deref()
        .unwrap_or(wanaku_types::registry::DEFAULT_NAMESPACE)
        .to_owned()
}

/// Read a required, non-empty string field of a discovered item.
fn required_str<'a>(item: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    item.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// Read an optional string field of a discovered item.
fn optional_str<'a>(item: &'a serde_json::Value, key: &str) -> &'a str {
    item.get(key).and_then(|v| v.as_str()).unwrap_or_default()
}

/// Convert discovered tools into registry entries. Items without a name are
/// skipped.
fn tool_entries(forward: &ForwardEntry, tools: &[serde_json::Value]) -> Vec<ToolEntry> {
    tools
        .iter()
        .filter_map(|tool_json| {
            let Some(name) = required_str(tool_json, "name") else {
                warn!(forward = %forward.name, "skipping forwarded tool with missing or empty name");
                return None;
            };
            let mcp = match ToolDefinitionMetadata::from_mcp_definition(tool_json) {
                Ok(metadata) => metadata,
                Err(error) => {
                    warn!(tool = %name, forward = %forward.name, %error, "skipping forwarded tool with invalid definition metadata");
                    return None;
                }
            };
            info!(tool = %name, forward = %forward.name, "discovered forwarded tool");
            Some(tool_entry(forward, name, mcp, tool_json))
        })
        .collect()
}

fn tool_entry(
    forward: &ForwardEntry,
    name: &str,
    mcp: ToolDefinitionMetadata,
    item: &serde_json::Value,
) -> ToolEntry {
    ToolEntry {
        name: name.to_owned(),
        description: optional_str(item, "description").to_owned(),
        uri: forward.address.clone(),
        type_: MCP_FORWARD_TYPE.to_owned(),
        mcp,
        input_schema: item
            .get("inputSchema")
            .cloned()
            .unwrap_or(serde_json::json!({"type": "object"})),
        labels: forward.labels.clone(),
        id: None,
        namespace: Some(forward_namespace(forward)),
        forward_id: Some(forward.forward_id().to_owned()),
        enabled: true,
    }
}

/// Convert discovered resources and resource templates into registry entries.
/// Items without a name or a URI (or URI template) are skipped.
#[expect(clippy::too_many_lines, reason = "resource and template conversion")]
fn resource_entries(
    forward: &ForwardEntry,
    resources: &[serde_json::Value],
    templates: &[serde_json::Value],
) -> Vec<ResourceEntry> {
    let namespace = forward_namespace(forward);
    let entry = |item: &serde_json::Value, name: &str, location: &str, labels| ResourceEntry {
        name: name.to_owned(),
        description: optional_str(item, "description").to_owned(),
        location: location.to_owned(),
        type_: MCP_FORWARD_TYPE.to_owned(),
        mime_type: optional_str(item, "mimeType").to_owned(),
        labels,
        id: None,
        namespace: Some(namespace.clone()),
        forward_id: Some(forward.forward_id().to_owned()),
        enabled: true,
    };

    let plain = resources.iter().filter_map(|res_json| {
        match (required_str(res_json, "name"), required_str(res_json, "uri")) {
            (Some(name), Some(uri)) => {
                info!(resource = %name, forward = %forward.name, "discovered forwarded resource");
                Some(entry(res_json, name, uri, HashMap::new()))
            }
            _ => {
                warn!(forward = %forward.name, "skipping forwarded resource with missing or empty name or uri");
                None
            }
        }
    });
    let templated = templates.iter().filter_map(|tmpl_json| {
        match (required_str(tmpl_json, "name"), required_str(tmpl_json, "uriTemplate")) {
            (Some(name), Some(uri_template)) => {
                info!(template = %name, uri_template = %uri_template, forward = %forward.name, "discovered forwarded resource template");
                let labels = HashMap::from([(
                    wanaku_types::registry::IS_TEMPLATE_LABEL.to_owned(),
                    "true".to_owned(),
                )]);
                Some(entry(tmpl_json, name, uri_template, labels))
            }
            _ => {
                warn!(forward = %forward.name, "skipping forwarded template with missing or empty name or uriTemplate");
                None
            }
        }
    });
    plain.chain(templated).collect()
}

/// Convert discovered prompts into registry entries. Items without a name are
/// skipped.
#[expect(clippy::too_many_lines, reason = "prompt and argument conversion")]
fn prompt_entries(forward: &ForwardEntry, prompts: &[serde_json::Value]) -> Vec<PromptEntry> {
    let namespace = forward_namespace(forward);
    prompts
        .iter()
        .filter_map(|prompt_json| {
            let Some(name) = required_str(prompt_json, "name") else {
                warn!(forward = %forward.name, "skipping forwarded prompt with missing or empty name");
                return None;
            };
            let arguments = prompt_json
                .get("arguments")
                .and_then(|a| a.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|arg| {
                            Some(wanaku_types::registry::PromptArgument {
                                name: arg.get("name")?.as_str()?.to_owned(),
                                description: optional_str(arg, "description").to_owned(),
                                required: arg
                                    .get("required")
                                    .and_then(serde_json::Value::as_bool)
                                    .unwrap_or(false),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            info!(prompt = %name, forward = %forward.name, "discovered forwarded prompt");
            Some(PromptEntry {
                name: name.to_owned(),
                description: optional_str(prompt_json, "description").to_owned(),
                arguments,
                messages: Vec::new(),
                id: None,
                namespace: Some(namespace.clone()),
                forward_id: Some(forward.forward_id().to_owned()),
                enabled: true,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::{Context, Result, ensure};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use wanaku_infra::credentials::{
        CredentialAuditRecord, CredentialAuditSink, CredentialBroker, CredentialRedactor,
    };
    use wanaku_infra::mcp_client::McpClientError;
    use wanaku_infra::registry::RuntimeRegistry;
    use wanaku_types::credentials::{CredentialPurpose, FakeResolver, ResolverRegistry};
    use wanaku_types::registry::{BindingRegistry, ForwardEntry, ForwardRegistry};

    use super::{REDACTED_AUTH_PREFIX, discovery_failure};
    use crate::lifecycle::Lifecycle;
    use crate::reconnect::{Reconnect, Schedule};

    struct AuditSink;

    impl CredentialAuditSink for AuditSink {
        fn record_credential_audit(&self, _record: &CredentialAuditRecord) {}
    }

    #[tokio::test]
    async fn reconnect_pauses_when_bound_credential_redacts_auth_diagnostic() -> Result<()> {
        for (status, error) in [
            (
                "401 Unauthorized",
                McpClientError::AuthRequired {
                    url: "[redacted]".to_owned(),
                },
            ),
            (
                "403 Forbidden",
                McpClientError::InsufficientScope {
                    url: "[redacted]".to_owned(),
                },
            ),
        ] {
            verify_credential_denial(status, &error.to_string()).await?;
        }
        Ok(())
    }

    async fn verify_credential_denial(status: &str, diagnostic: &str) -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let registry = credential_registry(&origin)?;
        let reconnect = credential_reconnect(&registry, diagnostic);
        let mut retries = HashMap::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            let (_, fixture) = tokio::join!(
                reconnect.refresh_unavailable(&mut retries),
                reject_bound_credential(&listener, status, diagnostic),
            );
            fixture
        })
        .await??;
        assert!(matches!(retries["remote"].schedule, Schedule::Paused));
        verify_restored_denial(&registry, &reconnect, &listener).await
    }

    #[tokio::test]
    async fn bootstrap_preserves_redacted_denial_without_another_probe() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let registry = credential_registry(&format!("http://{}", listener.local_addr()?))?;
        let diagnostic = McpClientError::InsufficientScope {
            url: "[redacted]".to_owned(),
        }
        .to_string();
        let reconnect = credential_reconnect(&registry, &diagnostic);
        tokio::time::timeout(Duration::from_secs(5), async {
            let (_, fixture) = tokio::join!(
                super::super::discover_configured_forward(
                    &registry,
                    &reconnect.broker,
                    &reconnect.audit_sink,
                    "remote",
                ),
                reject_bound_credential(&listener, "403 Forbidden", &diagnostic)
            );
            fixture
        })
        .await??;
        verify_restored_denial(&registry, &reconnect, &listener).await
    }

    async fn verify_restored_denial(
        registry: &RuntimeRegistry,
        reconnect: &Reconnect,
        listener: &TcpListener,
    ) -> Result<()> {
        let entry = registry
            .get_forward("remote")
            .context("forward must remain registered")?;
        assert_eq!(
            entry.status_message.as_deref(),
            Some("Forward discovery denied: <redacted>")
        );
        let mut restored_retries = HashMap::new();
        tokio::select! {
            _ = listener.accept() => anyhow::bail!("paused forward was probed again"),
            () = reconnect.refresh_unavailable(&mut restored_retries) => {}
        }
        assert!(matches!(
            restored_retries["remote"].schedule,
            Schedule::Paused
        ));
        Ok(())
    }

    fn credential_reconnect(registry: &RuntimeRegistry, secret: &str) -> Reconnect {
        let resolver = FakeResolver::new().with_value("credential", secret);
        Reconnect {
            lifecycle: Lifecycle::new(registry.clone()),
            broker: Arc::new(CredentialBroker::new(
                ResolverRegistry::new().with_resolver(Arc::new(resolver)),
            )),
            audit_sink: Arc::new(AuditSink),
            interval: Duration::from_millis(1),
        }
    }

    fn credential_registry(origin: &str) -> Result<RuntimeRegistry> {
        let forward = serde_json::from_value(serde_json::json!({
            "name": "remote",
            "address": format!("{origin}/mcp"),
            "available": false,
            "credentialBindings": {"discovery": "credential"}
        }))?;
        let binding = serde_json::from_value(serde_json::json!({
            "id": "credential",
            "forwardId": "remote",
            "origin": origin,
            "mechanism": {"type": "named_header", "header": "X-Test-Credential"},
            "secretRefs": ["fake:credential"],
            "allowedPurposes": ["discovery"]
        }))?;
        let registry = RuntimeRegistry::new();
        registry.register_forward(forward);
        registry.register_binding(binding);
        Ok(registry)
    }

    async fn reject_bound_credential(
        listener: &TcpListener,
        status: &str,
        secret: &str,
    ) -> Result<()> {
        let (stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(stream);
        read_credential_request(&mut reader, secret).await?;
        let response = format!(
            "HTTP/1.1 {status}\r\nWWW-Authenticate: Bearer error=\"insufficient_scope\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        reader.get_mut().write_all(response.as_bytes()).await?;
        Ok(())
    }

    async fn read_credential_request(
        reader: &mut BufReader<TcpStream>,
        secret: &str,
    ) -> Result<()> {
        let mut line = String::new();
        let mut authorized = false;
        let mut length = 0;
        loop {
            ensure!(
                reader.read_line(&mut line).await? > 0,
                "incomplete fixture request"
            );
            if line == "\r\n" {
                break;
            }
            if let Some((header, value)) = line.split_once(':') {
                if header.eq_ignore_ascii_case("x-test-credential") {
                    authorized = value.trim() == secret;
                }
                if header.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse()?;
                }
            }
            line.clear();
        }
        ensure!(authorized, "discovery credential was not injected");
        reader.read_exact(&mut vec![0; length]).await?;
        Ok(())
    }

    #[test]
    fn credential_redaction_preserves_typed_denial() -> Result<()> {
        let mut forward: ForwardEntry = serde_json::from_value(serde_json::json!({
            "name": "remote",
            "address": "https://example.test/mcp"
        }))?;
        forward.credential_bindings =
            HashMap::from([(CredentialPurpose::Discovery, "credential".to_owned())]);
        for error in [
            McpClientError::AuthRequired {
                url: "[redacted]".to_owned(),
            },
            McpClientError::InsufficientScope {
                url: "[redacted]".to_owned(),
            },
            McpClientError::Timeout {
                url: "[redacted]".to_owned(),
            },
        ] {
            let redactor = CredentialRedactor::from_patterns(vec![error.to_string()]);
            let failure = discovery_failure(&forward, &redactor, &error);
            let denied = !matches!(error, McpClientError::Timeout { .. });
            assert_eq!(failure.denied, denied);
            let expected = if denied {
                format!("{REDACTED_AUTH_PREFIX}<redacted>")
            } else {
                "<redacted>".to_owned()
            };
            assert_eq!(failure.message, expected);
        }
        Ok(())
    }
}
