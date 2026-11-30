use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use http::{HeaderName, HeaderValue, Method, StatusCode};
use rmcp::model::{
    ClientConfig, ErrorCode, PaginatedRequestParams, ProtocolVersion, ServerPeerInfo,
};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{RoleClient, ServiceError, ServiceExt as _};
use wanaku_infra::mcp_client::{ForwardDiscovery, Listing, McpClientError};
use wanaku_types::registry::McpServerInfo;

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PAGES: usize = 100;
const MAX_ITEMS: usize = 500;
const REDACTED_URL: &str = "[redacted]";

type Client = RunningService<RoleClient, ClientConfig>;

/// rmcp does not retain the structured status for every HTTP failure. Record
/// authorization statuses on this discovery's HTTP client before rmcp consumes
/// them. The retry classifier observes responses and never requests retries.
#[derive(Clone, Default)]
struct Denial(Arc<AtomicU16>);

impl Denial {
    fn client(&self) -> Result<reqwest::Client, reqwest::Error> {
        let denial = self.clone();
        reqwest::Client::builder()
            .retry(reqwest::retry::never().classify_fn(move |exchange| {
                // A side-channel GET or session cleanup can have a different
                // policy from the POST carrying the actual discovery request.
                if *exchange.method() == Method::POST
                    && let Some(status @ (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) =
                        exchange.status()
                {
                    denial.0.store(status.as_u16(), Ordering::Relaxed);
                }
                exchange.success()
            }))
            .build()
    }

    fn error(&self) -> Option<McpClientError> {
        match self.0.load(Ordering::Relaxed) {
            401 => Some(McpClientError::AuthRequired {
                url: REDACTED_URL.to_owned(),
            }),
            403 => Some(McpClientError::InsufficientScope {
                url: REDACTED_URL.to_owned(),
            }),
            _ => None,
        }
    }
}

pub(super) async fn discover_forward(
    url: &str,
    headers: HashMap<HeaderName, HeaderValue>,
) -> Result<ForwardDiscovery, McpClientError> {
    let denial = Denial::default();
    let client = Box::pin(connect(url, headers, &denial)).await?;
    Box::pin(discover_capabilities(&client, &denial)).await
}

async fn connect(
    url: &str,
    headers: HashMap<HeaderName, HeaderValue>,
    denial: &Denial,
) -> Result<Client, McpClientError> {
    let client = denial.client().map_err(|_| handshake_failed())?;
    let config = StreamableHttpClientTransportConfig::with_uri(url).custom_headers(headers);
    let transport = StreamableHttpClientTransport::with_client(client, config);
    let client_config =
        ClientConfig::default().with_protocol_version(ProtocolVersion::LATEST_WITH_INITIALIZE);
    match tokio::time::timeout(TIMEOUT, Box::pin(client_config.serve(transport))).await {
        Ok(Ok(client)) => {
            tracing::debug!(target: "wanaku_infra::mcp_client", "connected to MCP server for forward discovery");
            Ok(client)
        }
        Ok(Err(_)) => Err(denial.error().unwrap_or_else(handshake_failed)),
        Err(_) => Err(denial.error().unwrap_or_else(|| McpClientError::Timeout {
            url: REDACTED_URL.to_owned(),
        })),
    }
}

fn handshake_failed() -> McpClientError {
    McpClientError::Connection {
        url: REDACTED_URL.to_owned(),
        message: "MCP handshake failed".to_owned(),
    }
}

async fn discover_capabilities(
    client: &Client,
    denial: &Denial,
) -> Result<ForwardDiscovery, McpClientError> {
    let server_info = client.peer_info().as_deref().and_then(server_info);
    let tools = Box::pin(list_all_pages("tools/list", denial, |params| async move {
        let page = Box::pin(client.list_tools(Some(params))).await?;
        Ok((page.tools, page.next_cursor))
    }))
    .await?;
    let (resources, resource_templates) =
        Box::pin(list_resource_capabilities(client, denial)).await?;
    let prompts = Box::pin(list_all_pages(
        "prompts/list",
        denial,
        |params| async move {
            let page = Box::pin(client.list_prompts(Some(params))).await?;
            Ok((page.prompts, page.next_cursor))
        },
    ))
    .await?;
    Ok(ForwardDiscovery {
        server_info,
        tools,
        resources,
        resource_templates,
        prompts,
    })
}

async fn list_resource_capabilities(
    client: &Client,
    denial: &Denial,
) -> Result<(Listing, Listing), McpClientError> {
    let resources = Box::pin(list_all_pages(
        "resources/list",
        denial,
        |params| async move {
            let page = Box::pin(client.list_resources(Some(params))).await?;
            Ok((page.resources, page.next_cursor))
        },
    ))
    .await?;
    let templates = Box::pin(list_all_pages(
        "resources/templates/list",
        denial,
        |params| async move {
            let page = Box::pin(client.list_resource_templates(Some(params))).await?;
            Ok((page.resource_templates, page.next_cursor))
        },
    ))
    .await?;
    Ok((resources, templates))
}

fn server_info(info: &ServerPeerInfo) -> Option<McpServerInfo> {
    let implementation = info.server_info.as_ref()?;
    let available = &info.capabilities;
    let capabilities = [
        ("tools", available.tools.is_some()),
        ("resources", available.resources.is_some()),
        ("prompts", available.prompts.is_some()),
        ("logging", available.logging.is_some()),
        ("completions", available.completions.is_some()),
    ]
    .into_iter()
    .filter(|(_, supported)| *supported)
    .map(|(name, _)| name.to_owned())
    .collect();
    let extensions = available
        .extensions
        .as_ref()
        .map(|extensions| extensions.keys().cloned().collect())
        .unwrap_or_default();
    Some(McpServerInfo {
        server_name: implementation.name.clone(),
        version: implementation.version.clone(),
        description: implementation.description.clone(),
        website_url: implementation.website_url.clone(),
        capabilities,
        extensions,
        instructions: info.instructions.clone(),
    })
}

async fn list_all_pages<T, F, Fut>(
    method: &str,
    denial: &Denial,
    fetch: F,
) -> Result<Listing, McpClientError>
where
    T: serde::Serialize,
    F: Fn(PaginatedRequestParams) -> Fut,
    Fut: Future<Output = Result<(Vec<T>, Option<String>), ServiceError>>,
{
    let mut items = Vec::new();
    let mut cursor = None;
    for page_index in 0..MAX_PAGES {
        let params = PaginatedRequestParams::default().with_cursor(cursor);
        let response = tokio::time::timeout(TIMEOUT, Box::pin(fetch(params))).await;
        let (page, next) = match response {
            Ok(Ok(page)) => page,
            other => {
                return listing_error(method, page_index, denial, other.map(|r| r.map(|_| ())));
            }
        };
        cursor = next.filter(|next| !next.is_empty());
        let remaining = MAX_ITEMS - items.len();
        if page.len() > remaining || (page.len() == remaining && cursor.is_some()) {
            return Ok(Listing::Incomplete(format!(
                "{method} exceeds the {MAX_ITEMS} item limit"
            )));
        }
        items.extend(page);
        if cursor.is_none() {
            return Ok(complete_listing(items));
        }
    }
    Ok(Listing::Incomplete(format!(
        "{method} did not end within {MAX_PAGES} pages"
    )))
}

fn complete_listing<T: serde::Serialize>(items: Vec<T>) -> Listing {
    Listing::Complete(
        items
            .into_iter()
            .filter_map(|item| serde_json::to_value(item).ok())
            .collect(),
    )
}

fn listing_error(
    method: &str,
    page: usize,
    denial: &Denial,
    result: Result<Result<(), ServiceError>, tokio::time::error::Elapsed>,
) -> Result<Listing, McpClientError> {
    if let Some(error) = denial.error() {
        return Err(error);
    }
    match result {
        Ok(Err(ServiceError::McpError(error)))
            if page == 0 && error.code == ErrorCode::METHOD_NOT_FOUND =>
        {
            Ok(Listing::Unsupported)
        }
        Ok(_) => Ok(Listing::Incomplete(format!("{method} failed"))),
        Err(_) => Ok(Listing::Incomplete(format!("{method} timed out"))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use anyhow::{Context, Result, ensure};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use wanaku_infra::mcp_client::McpClientError;

    use super::discover_forward;

    #[tokio::test]
    async fn classifies_bare_handshake_denial_and_server_failure() -> Result<()> {
        let denied = probe_response("403 Forbidden", "initialize").await?;
        assert!(matches!(denied, McpClientError::InsufficientScope { .. }));
        let transient = probe_response("500 Internal Server Error", "initialize").await?;
        assert!(matches!(transient, McpClientError::Connection { .. }));
        Ok(())
    }

    #[tokio::test]
    async fn preserves_bare_authorization_failures_from_capability_listings() -> Result<()> {
        let required = probe_response("401 Unauthorized", "tools/list").await?;
        assert!(matches!(required, McpClientError::AuthRequired { .. }));
        let denied = probe_response("403 Forbidden", "tools/list").await?;
        assert!(matches!(denied, McpClientError::InsufficientScope { .. }));
        Ok(())
    }

    async fn probe_response(status: &str, method: &str) -> Result<McpClientError> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}/mcp", listener.local_addr()?);
        let (probe, fixture) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(
                discover_forward(&address, HashMap::new()),
                reject_request(&listener, status, method),
            )
        })
        .await?;
        fixture?;
        probe.err().context("discovery unexpectedly succeeded")
    }

    async fn reject_request(listener: &TcpListener, status: &str, method: &str) -> Result<()> {
        if method == "tools/list" {
            reply(listener, "initialize", "200 OK").await?;
            reply(listener, "notifications/initialized", "202 Accepted").await?;
        }
        reply(listener, method, status).await
    }

    async fn reply(listener: &TcpListener, method: &str, status: &str) -> Result<()> {
        let (stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(stream);
        let length = content_length(&mut reader).await?;
        let mut request = vec![0; length];
        reader.read_exact(&mut request).await?;
        let request: Value = serde_json::from_slice(&request)?;
        assert_eq!(request["method"], method);
        let body = if status == "200 OK" {
            json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "result": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fixture", "version": "1"}
                }
            })
            .to_string()
        } else {
            String::new()
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        reader.get_mut().write_all(response.as_bytes()).await?;
        Ok(())
    }

    async fn content_length(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Result<usize> {
        let mut length = None;
        let mut line = String::new();
        loop {
            line.clear();
            ensure!(
                reader.read_line(&mut line).await? != 0,
                "incomplete HTTP request"
            );
            if line == "\r\n" {
                return length.context("content-length missing");
            }
            if let Some((header, value)) = line.split_once(':')
                && header.eq_ignore_ascii_case("content-length")
            {
                length = Some(value.trim().parse()?);
            }
        }
    }
}
