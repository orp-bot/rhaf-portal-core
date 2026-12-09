use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use reqwest::Method;
use serde_json::{Value, json};
use wanaku_types::persistence::RegistrySnapshot;
use wanaku_types::registry::NamespaceEntry;

use super::{Harness, ITEM, lifecycle_request};
use crate::support::{Expected, http::names};

mod credential_logs;

const STATE: &str = "rhaf.lifecycle/state";
const PROGRESSIVE: &str = "managed-progressive";

impl Harness {
    pub async fn verify_lifecycle_recovery(&self) -> Result<()> {
        let core = self.start_core("lifecycle-seed.log").await?;
        let request = lifecycle_request(&self.fixture_url("/mcp"));
        let created = self.create_lifecycle_forward(&request).await?;
        core.stop().await?;
        self.install_intent_snapshot()?;

        let resumed = self.start_core("lifecycle-registering.log").await?;
        self.verify_resumed_registration(&created).await?;
        resumed.stop().await?;

        let deleting = self.lifecycle_snapshot()?;
        Box::pin(
            self.verify_cleanup_recovery(self.lifecycle_snapshot()?, "failedRegistrationCleanup"),
        )
        .await?;
        Box::pin(self.verify_cleanup_recovery(deleting, "deleting")).await
    }

    fn install_intent_snapshot(&self) -> Result<String> {
        let mut snapshot = self.lifecycle_snapshot()?;
        let index = snapshot
            .forwards
            .iter()
            .position(|forward| forward.name == "managed-fixture")
            .context("missing persisted forward")?;
        let mut forward = snapshot.forwards.remove(index);
        forward.namespace = None;
        forward.available = false;
        forward.server_info = None;
        forward.status_message = None;
        forward
            .labels
            .retain(|key, _| !key.starts_with("rhaf.lifecycle/"));
        snapshot
            .namespaces
            .retain(|entry| entry.name != PROGRESSIVE);
        let labels = &mut conventional_marker(&mut snapshot)?.labels;
        let intent = serde_json::to_string(&forward)?;
        labels.insert(STATE.to_owned(), "registering".to_owned());
        labels.insert("rhaf.lifecycle/intent".to_owned(), intent);
        let id = labels
            .get("rhaf.lifecycle/registration-id")
            .cloned()
            .context("missing persisted registration ID")?;
        self.save_json("data/registry.json", &snapshot)?;
        Ok(id)
    }

    async fn verify_resumed_registration(&self, created: &Value) -> Result<()> {
        let reply = self.lifecycle_request(Method::GET, ITEM, None).await?;
        ensure!(
            reply.status == 200,
            "registration did not resume: {}",
            reply.body
        );
        let recovered = &reply.body["data"];
        for field in [
            "registrationId",
            "name",
            "address",
            "labels",
            "state",
            "available",
        ] {
            ensure!(
                recovered[field] == created[field],
                "registration changed {field}"
            );
        }
        self.verify_lifecycle_persistence(recovered)
    }

    async fn verify_cleanup_recovery(
        &self,
        mut snapshot: RegistrySnapshot,
        state: &str,
    ) -> Result<()> {
        set_state(&mut snapshot, state);
        if state == "deleting" {
            // Simulate a crash after removing the forward and progressive namespace.
            snapshot
                .forwards
                .retain(|entry| entry.name != "managed-fixture");
            snapshot
                .namespaces
                .retain(|entry| entry.name != PROGRESSIVE);
        }
        self.save_json("data/registry.json", &snapshot)?;
        let restarted = self.start_core(&format!("lifecycle-{state}.log")).await?;
        let reply = self.lifecycle_request(Method::GET, ITEM, None).await?;
        ensure!(
            reply.status == 404,
            "{state} did not finish: {}",
            reply.body
        );
        self.verify_cleaned_snapshot()?;
        restarted.stop().await
    }

    fn verify_cleaned_snapshot(&self) -> Result<()> {
        let snapshot = self.lifecycle_snapshot()?;
        ensure!(
            snapshot
                .forwards
                .iter()
                .all(|entry| entry.name != "managed-fixture")
        );
        ensure!(
            snapshot
                .namespaces
                .iter()
                .all(|entry| !matches!(entry.name.as_str(), "managed-all" | PROGRESSIVE))
        );
        Ok(())
    }

    pub async fn verify_presentation_recovery(&self, expected: &Expected) -> Result<()> {
        self.verify_healthy_intent_replay().await?;
        self.verify_published_registration_recovery().await?;
        self.verify_missing_namespace_repair().await?;
        self.verify_foreign_namespace_preservation(expected).await
    }

    async fn verify_healthy_intent_replay(&self) -> Result<()> {
        let id = self.install_intent_snapshot()?;
        for log in ["lifecycle-intent-replay.log", "lifecycle-after-replay.log"] {
            let core = self.start_core(log).await?;
            let reply = self.lifecycle_request(Method::GET, ITEM, None).await?;
            ensure!(
                reply.status == 200,
                "registration retrieval failed: {}",
                reply.body
            );
            let forward = &reply.body["data"];
            ensure!(
                forward["registrationId"] == id,
                "replay changed registration ID"
            );
            ensure!(forward["state"] == "active" && forward["available"] == true);
            self.verify_lifecycle_persistence(forward)?;
            self.verify_conventional_after_repair().await?;
            core.stop().await?;
        }
        Ok(())
    }

    async fn verify_published_registration_recovery(&self) -> Result<()> {
        let mut snapshot = self.lifecycle_snapshot()?;
        let marker = conventional_marker(&mut snapshot)?;
        marker
            .labels
            .insert(STATE.to_owned(), "registering".to_owned());
        self.save_json("data/registry.json", &snapshot)?;
        let published = self
            .start_core("lifecycle-published-registering.log")
            .await?;
        let reply = self.lifecycle_request(Method::GET, ITEM, None).await?;
        ensure!(reply.status == 200 && reply.body["data"]["state"] == "active");
        self.verify_lifecycle_persistence(&reply.body["data"])?;
        self.verify_conventional_after_repair().await?;
        published.stop().await
    }

    async fn verify_missing_namespace_repair(&self) -> Result<()> {
        let mut snapshot = self.lifecycle_snapshot()?;
        snapshot
            .namespaces
            .retain(|entry| entry.name != PROGRESSIVE);
        self.save_json("data/registry.json", &snapshot)?;
        let repaired = self.start_core("lifecycle-active-repair.log").await?;
        let reply = self.lifecycle_request(Method::GET, ITEM, None).await?;
        ensure!(reply.status == 200);
        self.verify_lifecycle_persistence(&reply.body["data"])?;
        self.verify_conventional_after_repair().await?;
        repaired.stop().await
    }

    async fn verify_foreign_namespace_preservation(&self, expected: &Expected) -> Result<()> {
        let foreign = self.install_foreign_progressive_namespace()?;
        let conflicted = self.start_core("lifecycle-active-conflict.log").await?;
        self.verify_conventional_after_repair().await?;
        let read = self
            .http
            .call(
                &self.conventional_url(),
                "read_state",
                json!({"target": expected.state["target"]}),
            )
            .await?;
        ensure!(
            read == expected.state,
            "progressive conflict blocked the read"
        );
        conflicted.stop().await?;
        let snapshot = self.lifecycle_snapshot()?;
        ensure!(
            snapshot
                .namespaces
                .iter()
                .any(|entry| entry.name == PROGRESSIVE && entry.labels == foreign)
        );
        Ok(())
    }

    fn install_foreign_progressive_namespace(
        &self,
    ) -> Result<std::collections::HashMap<String, String>> {
        let mut snapshot = self.lifecycle_snapshot()?;
        let progressive = snapshot
            .namespaces
            .iter_mut()
            .find(|entry| entry.name == PROGRESSIVE)
            .context("progressive namespace was not repaired")?;
        // An unrelated namespace with the same name must remain foreign.
        progressive.labels.clear();
        progressive
            .labels
            .insert("owner".to_owned(), "foreign".to_owned());
        let foreign = progressive.labels.clone();
        self.save_json("data/registry.json", &snapshot)?;
        Ok(foreign)
    }

    async fn verify_conventional_after_repair(&self) -> Result<()> {
        let list = self
            .http
            .rpc(&self.conventional_url(), "tools/list", None, Some(1))
            .await?;
        let tools = &list.body["tools"];
        ensure!(tools.as_array().is_some_and(|entries| entries.len() == 2));
        ensure!(names(tools)? == BTreeSet::from(["read_state".to_owned(), "set_state".to_owned()]));
        Ok(())
    }

    fn conventional_url(&self) -> String {
        format!("http://{}/managed-all/mcp", self.mcp)
    }
}

fn conventional_marker(snapshot: &mut RegistrySnapshot) -> Result<&mut NamespaceEntry> {
    snapshot
        .namespaces
        .iter_mut()
        .find(|entry| entry.name == "managed-all")
        .context("missing conventional marker")
}

fn set_state(snapshot: &mut RegistrySnapshot, state: &str) {
    for entry in &mut snapshot.namespaces {
        if matches!(entry.name.as_str(), "managed-all" | PROGRESSIVE) {
            entry.labels.insert(STATE.to_owned(), state.to_owned());
        }
    }
}
