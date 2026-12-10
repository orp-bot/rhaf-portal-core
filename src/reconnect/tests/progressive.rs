use std::sync::Arc;

use anyhow::{Context, Result};
use wanaku_feature_tool_handler::ToolHandlerFeature;
use wanaku_feature_tool_handler::state::HandlerState;
use wanaku_infra::registry::{DiscoveredForward, ForwardCapabilities, ForwardDiscoveryRequest};
use wanaku_server::management::WanakuManagementService;
use wanaku_types::registry::ToolRegistry;

use crate::lifecycle::Lifecycle;
use crate::progressive::{self, GENERATED_OWNER, ProgressiveHost};

use super::{RuntimeRegistry, forward, reconnect};

#[tokio::test]
async fn refresh_repairs_missing_tool_and_stale_probe_cannot_restore_deleted_owner() -> Result<()> {
    let registry = RuntimeRegistry::new();
    let directory = tempfile::tempdir()?;
    let (reconnect, handlers) = runtime(&registry, directory.path())?;
    let lifecycle = &reconnect.lifecycle;
    let initial = reserve(lifecycle).await?;
    probe(lifecycle, begin_refresh(lifecycle)?)
        .await
        .context("initial refresh")?;
    assert_owner(&handlers, &initial)?;

    registry.remove_tool("managed-progressive", "search");
    probe(lifecycle, begin_refresh(lifecycle)?)
        .await
        .context("repair refresh")?;
    assert!(registry.get_tool("managed-progressive", "search").is_some());
    let stale = begin_refresh(lifecycle)?;
    lifecycle.delete("remote", &reconnect.broker).await?;
    assert!(handlers.list().map_err(anyhow::Error::msg)?.is_empty());

    let replacement = reserve(lifecycle).await?;
    assert_ne!(initial, replacement);
    assert!(probe(lifecycle, stale).await.is_none());
    assert!(handlers.list().map_err(anyhow::Error::msg)?.is_empty());
    probe(lifecycle, begin_refresh(lifecycle)?)
        .await
        .context("new registration refresh")?;
    assert_owner(&handlers, &replacement)?;
    Ok(())
}

fn runtime(
    registry: &RuntimeRegistry,
    directory: &std::path::Path,
) -> Result<(super::Reconnect, HandlerState)> {
    let mut reconnect = reconnect(registry);
    let feature = ToolHandlerFeature::new(registry.clone());
    let state = feature.state();
    let management = Arc::new(WanakuManagementService::new(
        registry.clone(),
        Arc::clone(&reconnect.broker),
        None,
        vec![Box::new(feature)],
    ));
    reconnect.lifecycle = reconnect.lifecycle.with_progressive(ProgressiveHost::new(
        management,
        progressive::install(directory)?,
        rhaf_progressive::DEFAULT_SEARCH_MAXIMUM,
    ));
    Ok((reconnect, state))
}

async fn reserve(lifecycle: &Lifecycle) -> Result<String> {
    use wanaku_types::registry::ForwardRegistry as _;
    let registration = lifecycle.reserve("remote", "managed").await?;
    let mut entry = forward("offline");
    registration.apply_to_forward(&mut entry)?;
    lifecycle.registry().register_forward(entry);
    lifecycle.activate(&registration).await?;
    Ok(registration.id().to_owned())
}

fn begin_refresh(lifecycle: &Lifecycle) -> Result<ForwardDiscoveryRequest> {
    lifecycle
        .registry()
        .begin_forward_refresh("remote")
        .context("refresh request")
}

async fn probe(lifecycle: &Lifecycle, request: ForwardDiscoveryRequest) -> Option<()> {
    let discovery = DiscoveredForward {
        server_info: None,
        capabilities: ForwardCapabilities {
            tools: Vec::new(),
            resources: Vec::new(),
            prompts: Vec::new(),
        },
    };
    super::super::publish_probe(lifecycle, (request, Ok(discovery), false), true)
        .await
        .map(|_| ())
}

fn assert_owner(handlers: &HandlerState, owner: &str) -> Result<()> {
    let definitions = handlers.list().map_err(anyhow::Error::msg)?;
    assert_eq!(definitions.len(), 3);
    for definition in definitions {
        assert_eq!(definition.tool.labels[GENERATED_OWNER], owner);
        assert!(definition.tool.forward_id.is_none());
    }
    Ok(())
}
