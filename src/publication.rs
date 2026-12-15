use std::sync::Arc;

use bytes::Bytes;
use praxis_filter::{
    AnyFilter, BodyAccess, BodyMode, FilterAction, FilterError, FilterFactory, FilterRegistry,
    HttpFilter, HttpFilterContext,
};
use rhaf_portal_core::lifecycle::Reservations;
use rhaf_portal_core::progressive::GENERATED_OWNER;
use serde_json::Value;
use tokio::sync::Mutex;
use wanaku_infra::registry::RuntimeRegistry;
use wanaku_types::mcp_methods::{TOOLS_CALL, TOOLS_LIST};
use wanaku_types::metadata::MCP_METHOD_KEY;
use wanaku_types::{
    NAMESPACE_METADATA_KEY, VIRTUAL_NAMESPACE_METADATA_KEY,
    wasm::{HostError, InvocationContext, McpHostClient, McpHostFactory, ResolvedTool, ToolTarget},
};

const NAME: &str = "rhaf_tool_list";

pub fn register(
    registry: &mut FilterRegistry,
    reservations: &Arc<Mutex<Reservations>>,
) -> Result<(), FilterError> {
    let AnyFilter::Http(tool_list) =
        registry.create("wanaku_tool_list", &serde_yaml::Value::Null)?
    else {
        return Err("Wanaku tool list must be an HTTP filter".into());
    };
    let tool_list: Arc<dyn HttpFilter> = tool_list.into();
    let reservations = Arc::clone(reservations);
    registry.register(
        NAME,
        FilterFactory::Http(Arc::new(move |_| {
            Ok(Box::new(ToolPublication {
                tool_list: Arc::clone(&tool_list),
                reservations: Arc::clone(&reservations),
            }))
        })),
    )
}

struct ToolPublication {
    tool_list: Arc<dyn HttpFilter>,
    reservations: Arc<Mutex<Reservations>>,
}

#[async_trait::async_trait]
impl HttpFilter for ToolPublication {
    fn name(&self) -> &'static str {
        NAME
    }

    fn request_body_access(&self) -> BodyAccess {
        self.tool_list.request_body_access()
    }

    fn request_body_mode(&self) -> BodyMode {
        self.tool_list.request_body_mode()
    }

    async fn on_request(
        &self,
        ctx: &mut HttpFilterContext<'_>,
    ) -> Result<FilterAction, FilterError> {
        self.tool_list.on_request(ctx).await
    }

    async fn on_request_body(
        &self,
        ctx: &mut HttpFilterContext<'_>,
        body: &mut Option<Bytes>,
        end_of_stream: bool,
    ) -> Result<FilterAction, FilterError> {
        if end_of_stream
            && ctx.get_metadata(MCP_METHOD_KEY) == Some(TOOLS_CALL)
            && ctx.get_metadata(VIRTUAL_NAMESPACE_METADATA_KEY).is_none()
            && let Some((target, catalog)) = self.progressive_scope(ctx).await
        {
            install_paired_client(ctx, target, catalog);
        }
        if !end_of_stream || ctx.get_metadata(MCP_METHOD_KEY) != Some(TOOLS_LIST) {
            return Ok(FilterAction::Continue);
        }
        // The pinned Wanaku host swaps handler tools separately from forward
        // inventory. Take the lifecycle guard while reading the combined list.
        let _publication = self.reservations.lock().await;
        self.tool_list
            .on_request_body(ctx, body, end_of_stream)
            .await
    }
}

impl ToolPublication {
    async fn progressive_scope(
        &self,
        ctx: &mut HttpFilterContext<'_>,
    ) -> Option<(ToolTarget, String)> {
        let ResolvedTool(tool) = ctx.extensions.get::<ResolvedTool>()?;
        let owner = tool.labels.get(GENERATED_OWNER)?;
        let namespace = ctx.get_metadata(NAMESPACE_METADATA_KEY)?;
        if tool.namespace.as_deref() != Some(namespace)
            || !matches!(tool.name.as_str(), "search" | "describe" | "invoke")
        {
            return None;
        }
        let registry = ctx.extensions.get::<RuntimeRegistry>()?;
        let registration = self
            .reservations
            .lock()
            .await
            .active_progressive_registration(registry, namespace)?;
        if registration.id() != owner {
            return None;
        }
        let target = ToolTarget {
            namespace: namespace.to_owned(),
            name: tool.name.clone(),
            binding_id: tool.id.clone(),
        };
        Some((target, registration.conventional_namespace()))
    }
}

fn install_paired_client(ctx: &mut HttpFilterContext<'_>, target: ToolTarget, catalog: String) {
    let Some(factory) = ctx.extensions.get::<Arc<dyn McpHostFactory>>().cloned() else {
        return;
    };
    // Mirror Wanaku's handler entry so both clients share ancestry, deadline
    // and call budget. Restore routing before the outer call continues.
    let parent = ctx
        .extensions
        .get::<InvocationContext>()
        .cloned()
        .unwrap_or_default();
    let Ok(child) = parent.enter(target.clone()) else {
        return;
    };
    ctx.extensions.insert(child);
    ctx.set_metadata(NAMESPACE_METADATA_KEY, catalog.clone());
    let paired = factory.create(ctx);
    ctx.set_metadata(NAMESPACE_METADATA_KEY, target.namespace);
    ctx.extensions.insert(parent);
    if let Ok(client) = paired {
        let scoped: Arc<dyn McpHostFactory> = Arc::new(PairedFactory {
            factory,
            catalog,
            client,
        });
        ctx.extensions.insert(scoped);
    }
}

struct PairedFactory {
    factory: Arc<dyn McpHostFactory>,
    catalog: String,
    client: Arc<dyn McpHostClient>,
}

impl McpHostFactory for PairedFactory {
    fn create(&self, ctx: &HttpFilterContext<'_>) -> Result<Arc<dyn McpHostClient>, HostError> {
        Ok(Arc::new(PairedClient {
            local: self.factory.create(ctx)?,
            catalog: self.catalog.clone(),
            paired: self.client.clone(),
        }))
    }
}

struct PairedClient {
    local: Arc<dyn McpHostClient>,
    catalog: String,
    paired: Arc<dyn McpHostClient>,
}

#[async_trait::async_trait]
impl McpHostClient for PairedClient {
    async fn request(
        &self,
        method: &str,
        namespace: &str,
        params: Value,
    ) -> Result<Value, HostError> {
        let client = if namespace == self.catalog {
            &self.paired
        } else {
            &self.local
        };
        client.request(method, namespace, params).await
    }
}
