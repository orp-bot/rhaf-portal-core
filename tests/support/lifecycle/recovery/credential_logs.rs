use std::process::Command;
use std::sync::{
    Arc,
    atomic::{AtomicU16, Ordering},
};

use anyhow::{Result, ensure};
use rhaf_portal_core::lifecycle::{Lifecycle, WriteMode};
use serde_json::json;
use tokio::sync::mpsc;
use wanaku_infra::{
    credentials::CredentialBroker, persistence::FilePersistence, registry::RuntimeRegistry,
};
use wanaku_types::{
    credentials::{FakeResolver, NormalizedOrigin, ResolverRegistry},
    persistence::RegistrySnapshot,
};

use super::{Harness, lifecycle_request};
use crate::support::forward_logs::{INVALID_MCP_RESPONSE, MARKER, run_fixture, verify_targets};

const ISOLATION: &str = "RHAF_BOUND_REPLAY_LOG_TEST";
const CASE: &str = "credential_bound_registration_replay_redacts_transport_logs";

impl Harness {
    pub async fn verify_bound_replay_logs() -> Result<()> {
        if std::env::var_os(ISOLATION).is_none() {
            return check_captured_logs();
        }
        let harness = Self::management_only()?;
        Box::pin(run_fixture(
            200,
            "/mcp",
            async |address, status, targets| {
                Box::pin(harness.exercise_bound_replay(address, status, targets)).await
            },
        ))
        .await
    }

    async fn exercise_bound_replay(
        &self,
        address: &str,
        status: &AtomicU16,
        targets: &mut mpsc::UnboundedReceiver<String>,
    ) -> Result<()> {
        let broker = Arc::new(CredentialBroker::new(
            ResolverRegistry::new().with_resolver(Arc::new(
                FakeResolver::new().with_value("credential", MARKER),
            )),
        ));
        Box::pin(self.seed_bound_registration(address, &broker)).await?;
        verify_targets(targets, "/mcp", "initial credential-bound registration")?;
        let id = self.install_intent_snapshot()?;
        status.store(INVALID_MCP_RESPONSE, Ordering::Relaxed);

        let config =
            praxis_core::config::Config::from_yaml(include_str!("../../../../src/pipeline.yaml"))?;
        let _tracing = praxis_core::logging::init_tracing(&config)?;
        let lifecycle = self.persistent_lifecycle();
        Box::pin(lifecycle.recover(&broker, None)).await?;
        let forward = lifecycle.read("managed-fixture").await?;
        ensure!(forward.registration_id == id && forward.available == Some(false));
        ensure!(forward.credential_bindings.discovery.as_deref() == Some("replay-discovery"));
        ensure!(matches!(
            forward.state,
            rhaf_api::models::LifecycleState::Active
        ));
        verify_targets(targets, "/mcp", "credential-bound registration replay")
    }

    async fn seed_bound_registration(
        &self,
        address: &str,
        broker: &CredentialBroker,
    ) -> Result<()> {
        let binding = serde_json::from_value(json!({
            "id": "replay-discovery",
            "forwardId": "managed-fixture",
            "origin": NormalizedOrigin::from_address(address)?,
            "mechanism": {"type": "bearer"},
            "secretRefs": ["fake:credential"],
            "allowedPurposes": ["discovery"],
        }))?;
        std::fs::create_dir_all(self.data_dir())?;
        self.save_json(
            "data/registry.json",
            &RegistrySnapshot {
                bindings: vec![binding],
                ..RegistrySnapshot::default()
            },
        )?;
        let lifecycle = self.persistent_lifecycle();
        let mut request = lifecycle_request(address);
        request["credentialBindings"] = json!({"discovery": "replay-discovery"});
        let (_, forward) = Box::pin(lifecycle.write(
            serde_json::from_value(request)?,
            WriteMode::Create,
            broker,
            None,
        ))
        .await?;
        ensure!(forward.available == Some(true));
        Ok(())
    }

    fn persistent_lifecycle(&self) -> Lifecycle {
        let persistence = FilePersistence::new(self.data_dir().join("registry.json"));
        let registry = RuntimeRegistry::with_persistence(Arc::new(persistence));
        registry.load_persisted();
        Lifecycle::new(registry)
    }
}

fn check_captured_logs() -> Result<()> {
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", CASE, "--nocapture"])
        .env(ISOLATION, "1")
        .env("RUST_LOG", "info,rmcp::transport::worker=debug")
        .output()?;
    let logs = String::from_utf8([output.stdout, output.stderr].concat())?;
    ensure!(output.status.success(), "isolated replay failed: {logs}");
    ensure!(logs.contains("published forward with status message"));
    ensure!(!logs.contains(MARKER), "credential leaked in replay logs");
    ensure!(
        !logs
            .lines()
            .any(|line| line.contains("ERROR") && line.contains("rmcp::transport::worker")),
        "raw transport error leaked in replay logs"
    );
    Ok(())
}
