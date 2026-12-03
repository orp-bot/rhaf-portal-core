use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use wanaku_feature_audit::persistence::FileAuditPersistence;
use wanaku_infra::persistence::FilePersistence;
use wanaku_infra::registry::RuntimeRegistry;
use wanaku_types::audit::{AuditEvent, AuditPersistence};
use wanaku_types::persistence::{PersistenceBackend, PersistenceError, RegistrySnapshot};

pub struct BootstrapPersistence {
    directory: PathBuf,
    staging: tempfile::TempDir,
    active: Mutex<bool>,
    failed_audit: Mutex<Option<Vec<AuditEvent>>>,
}

impl BootstrapPersistence {
    pub fn new(directory: &Path) -> Result<Self> {
        Ok(Self {
            directory: directory.to_owned(),
            staging: tempfile::tempdir_in(directory)
                .context("cannot stage bootstrap persistence")?,
            active: Mutex::new(false),
            failed_audit: Mutex::new(None),
        })
    }

    pub fn activate(&self, registry: &RuntimeRegistry) -> Result<()> {
        // Drain queued bootstrap writes while the worker still targets staging.
        registry
            .flush_persistence(Duration::from_secs(10))
            .context("cannot flush bootstrap registry")?;
        let mut active = self
            .active
            .lock()
            .map_err(|_| anyhow::anyhow!("bootstrap persistence lock failed"))?;
        for filename in ["registry.json", "audit-events.json"] {
            let staged = self.staging.path().join(filename);
            if staged.is_file() {
                fs::rename(staged, self.directory.join(filename))
                    .context("cannot publish bootstrap persistence")?;
            }
        }
        File::open(&self.directory)
            .and_then(|directory| directory.sync_all())
            .context("cannot sync bootstrap persistence directory")?;
        File::open(self.staging.path())
            .and_then(|directory| directory.sync_all())
            .context("cannot sync bootstrap staging directory")?;
        *active = true;
        Ok(())
    }

    fn destination(&self, active: bool) -> &Path {
        if active {
            &self.directory
        } else {
            self.staging.path()
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "bounded synchronous shutdown backoff after request runtimes stop"
    )]
    pub fn retry_failed_audit(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .context("invalid audit shutdown flush timeout")?;
        let mut pending = self
            .failed_audit
            .lock()
            .map_err(|_| anyhow::anyhow!("audit shutdown flush lock failed"))?;
        while let Some(events) = pending.as_ref() {
            match FileAuditPersistence::new(self.directory.join("audit-events.json")).save(events) {
                Ok(()) => *pending = None,
                Err(_) if Instant::now() >= deadline => {
                    anyhow::bail!("audit shutdown flush failed")
                }
                Err(_) => std::thread::sleep(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(25)),
                ),
            }
        }
        Ok(())
    }
}

impl PersistenceBackend for BootstrapPersistence {
    fn load(&self) -> Result<RegistrySnapshot, PersistenceError> {
        FilePersistence::new(self.directory.join("registry.json")).load()
    }

    fn save(&self, snapshot: &RegistrySnapshot) -> Result<(), PersistenceError> {
        let active = self.active.lock().map_err(|_| {
            PersistenceError::Coordination("bootstrap persistence lock failed".to_owned())
        })?;
        let directory = self.destination(*active);
        let temporary = directory.join("registry.json.tmp");
        let content = serde_json::to_vec_pretty(snapshot)?;
        let mut file = File::create(&temporary)?;
        file.write_all(&content)?;
        file.sync_all()?;
        fs::rename(temporary, directory.join("registry.json"))?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }
}

impl AuditPersistence for BootstrapPersistence {
    fn load(&self) -> Result<Vec<AuditEvent>, String> {
        FileAuditPersistence::new(self.directory.join("audit-events.json")).load()
    }

    fn save(&self, events: &[AuditEvent]) -> Result<(), String> {
        let active = self
            .active
            .lock()
            .map_err(|_| "bootstrap persistence lock failed".to_owned())?;
        let mut pending = self
            .failed_audit
            .lock()
            .map_err(|_| "audit persistence retry lock failed".to_owned())?;
        let result = FileAuditPersistence::new(self.destination(*active).join("audit-events.json"))
            .save(events);
        *pending = match &result {
            Ok(()) => None,
            Err(_) => Some(events.to_vec()),
        };
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::BootstrapPersistence;
    use anyhow::Result;
    use wanaku_infra::registry::RuntimeRegistry;
    use wanaku_types::persistence::{PersistenceBackend, RegistrySnapshot};

    #[test]
    fn rejected_bootstrap_does_not_change_persisted_snapshot() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("registry.json");
        let audit = directory.path().join("audit-events.json");
        std::fs::write(&path, "{ }\n")?;
        std::fs::write(&audit, "[ ]\n")?;
        {
            let persistence = BootstrapPersistence::new(directory.path())?;
            PersistenceBackend::save(&persistence, &RegistrySnapshot::default())?;
            wanaku_types::audit::AuditPersistence::save(&persistence, &[])
                .map_err(anyhow::Error::msg)?;
            assert_eq!(std::fs::read_to_string(&path)?, "{ }\n");
            assert_eq!(std::fs::read_to_string(&audit)?, "[ ]\n");
        }
        assert_eq!(std::fs::read_to_string(&path)?, "{ }\n");
        assert_eq!(std::fs::read_to_string(&audit)?, "[ ]\n");
        Ok(())
    }

    #[test]
    fn successful_bootstrap_publishes_and_then_saves_to_data_directory() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let persistence = Arc::new(BootstrapPersistence::new(directory.path())?);
        let registry = RuntimeRegistry::with_persistence(persistence.clone());
        registry
            .try_register_forward(serde_json::from_value(serde_json::json!({
                "name": "probe", "address": "http://example.test", "available": false,
                "statusMessage": "previous denial"
            }))?)
            .map_err(anyhow::Error::msg)?;
        assert!(!directory.path().join("registry.json").exists());
        assert!(registry.update_forward_if(
            "probe",
            |_| true,
            |forward| forward.status_message = None
        ));
        persistence.activate(&registry)?;
        let published = PersistenceBackend::load(persistence.as_ref())?;
        assert_eq!(published.forwards[0].name, "probe");
        assert!(published.forwards[0].status_message.is_none());
        std::fs::remove_file(directory.path().join("registry.json"))?;
        PersistenceBackend::save(persistence.as_ref(), &RegistrySnapshot::default())?;
        assert!(directory.path().join("registry.json").is_file());
        Ok(())
    }

    #[test]
    fn failed_registry_save_preserves_snapshot_until_retry() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let persistence = BootstrapPersistence::new(directory.path())?;
        let registry = RuntimeRegistry::new();
        persistence.activate(&registry)?;
        let path = directory.path().join("registry.json");
        std::fs::write(&path, "{ }\n")?;
        let temporary = directory.path().join("registry.json.tmp");
        std::fs::create_dir(&temporary)?;
        let snapshot = RegistrySnapshot::default();
        assert!(PersistenceBackend::save(&persistence, &snapshot).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, "{ }\n");
        std::fs::remove_dir(&temporary)?;
        PersistenceBackend::save(&persistence, &snapshot)?;
        assert!(PersistenceBackend::load(&persistence)?.forwards.is_empty());
        assert!(!temporary.exists());
        Ok(())
    }
}

#[cfg(test)]
mod audit_flush_tests {
    use std::time::Duration;

    use anyhow::Result;
    use wanaku_infra::registry::RuntimeRegistry;
    use wanaku_types::audit::{AuditCategory, AuditDecision, AuditEvent, AuditPersistence};

    use super::BootstrapPersistence;

    fn failed_snapshot() -> Result<(tempfile::TempDir, BootstrapPersistence, AuditEvent)> {
        let directory = tempfile::tempdir()?;
        let persistence = BootstrapPersistence::new(directory.path())?;
        persistence.activate(&RuntimeRegistry::new())?;
        AuditPersistence::save(&persistence, &[]).map_err(anyhow::Error::msg)?;
        std::fs::create_dir(directory.path().join("audit-events.json.tmp"))?;
        let event = AuditEvent::new(
            AuditCategory::Decision,
            AuditDecision::Allow,
            "tools/call",
            "allowed",
            "Allowed",
        );
        assert!(AuditPersistence::save(&persistence, std::slice::from_ref(&event)).is_err());
        Ok((directory, persistence, event))
    }

    #[test]
    fn retries_failed_final_snapshot_after_storage_recovers() -> Result<()> {
        let (directory, persistence, event) = failed_snapshot()?;
        std::fs::remove_dir(directory.path().join("audit-events.json.tmp"))?;
        persistence.retry_failed_audit(Duration::from_millis(50))?;
        assert_eq!(
            AuditPersistence::load(&persistence).map_err(anyhow::Error::msg)?,
            vec![event]
        );
        Ok(())
    }

    #[test]
    fn unrecoverable_final_write_returns_error_and_keeps_pending_snapshot() -> Result<()> {
        let (_directory, persistence, _) = failed_snapshot()?;
        assert!(persistence.retry_failed_audit(Duration::ZERO).is_err());
        assert!(persistence.retry_failed_audit(Duration::ZERO).is_err());
        assert!(
            AuditPersistence::load(&persistence)
                .map_err(anyhow::Error::msg)?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn newer_successful_snapshot_clears_failed_snapshot() -> Result<()> {
        let (directory, persistence, _) = failed_snapshot()?;
        let temporary = directory.path().join("audit-events.json.tmp");
        std::fs::remove_dir(&temporary)?;
        AuditPersistence::save(&persistence, &[]).map_err(anyhow::Error::msg)?;
        std::fs::create_dir(temporary)?;
        persistence.retry_failed_audit(Duration::ZERO)?;
        assert!(
            AuditPersistence::load(&persistence)
                .map_err(anyhow::Error::msg)?
                .is_empty()
        );
        Ok(())
    }
}
