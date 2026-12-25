//! Pilot choices written into `config.yaml` by one writer task. Writes
//! coalesce per `section.key` as they are queued, so a stalled disk replaces
//! a pending value rather than dropping the newest one. Each batch goes
//! through the shared config writer ([`ados_config::store`]), which locks the
//! document against the node's other writers and keeps it owner-only.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ados_config::store::{section, update_config, ConfigWriteError};
use serde_norway::Value as Yaml;
use tokio::sync::Notify;

/// `section.key = value`.
pub type Entry = (&'static str, &'static str, String);

#[derive(Default)]
struct Pending {
    /// The last value of each queued `section.key`, in first-queued order.
    entries: Mutex<Vec<Entry>>,
    wake: Notify,
    /// Held from taking a batch until it is written: batches reach the file
    /// in the order they were taken, whoever writes them.
    gate: Mutex<()>,
}

/// The pending writes of one config file and the handle that queues them.
#[derive(Clone)]
pub struct Persister {
    path: Arc<PathBuf>,
    pending: Arc<Pending>,
}

impl Persister {
    /// A persister for `path`; [`Persister::start`] runs its writer task.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path: Arc::new(path),
            pending: Arc::default(),
        }
    }

    /// Run the writer task on the current runtime.
    pub fn start(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.pending.wake.notified().await;
                let w = this.clone();
                if let Err(e) = tokio::task::spawn_blocking(move || w.flush()).await {
                    tracing::warn!(error = %e, "pilot_config_persist_failed");
                }
            }
        });
    }

    /// Queue `section.key = value`, replacing a pending value of the same
    /// key. Never waits on the disk.
    pub fn send(&self, section: &'static str, key: &'static str, value: String) {
        {
            let mut q = self
                .pending
                .entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match q.iter_mut().find(|e| e.0 == section && e.1 == key) {
                Some(e) => e.2 = value,
                None => q.push((section, key, value)),
            }
        }
        self.pending.wake.notify_one();
    }

    /// Write every pending value now (blocking). The writer task calls it,
    /// and the service calls it once more at shutdown.
    pub fn flush(&self) {
        let _gate = self
            .pending
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let batch = std::mem::take(
            &mut *self
                .pending
                .entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if batch.is_empty() {
            return;
        }
        if let Err(e) = write(&self.path, &batch) {
            let keys: Vec<String> = batch.iter().map(|(s, k, _)| format!("{s}.{k}")).collect();
            tracing::warn!(error = %e, ?keys, "pilot_config_persist_failed");
        }
    }
}

/// Write every `section.key = value` of `entries` into the YAML config,
/// preserving every other key.
pub fn write(path: &Path, entries: &[Entry]) -> Result<(), ConfigWriteError> {
    update_config(path, |root| {
        for (name, key, value) in entries {
            // Integer-valued keys (the RC slot) are written as numbers.
            let v = value
                .parse::<i64>()
                .map(Yaml::from)
                .unwrap_or_else(|_| Yaml::from(value.as_str()));
            section(root, name).insert(Yaml::from(*key), v);
        }
        Ok(())
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::{AvoidMode, ControlMode, Settings};

    /// Poll `done` for up to 5 s.
    async fn eventually(mut done: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "persist did not land"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn read(p: &Path) -> serde_norway::Value {
        serde_norway::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn back_to_back_persists_both_land() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.yaml");
        std::fs::write(&p, "agent:\n  name: test\n").unwrap();
        let w = Persister::new(p.clone());
        w.start();
        w.send("control", "mode", "fc_manual".into());
        w.send("pilot", "avoid", "off".into());
        eventually(|| {
            let s = Settings::load(&p);
            s.control.mode == ControlMode::FcManual && s.pilot.avoid == AvoidMode::Off
        })
        .await;
        assert_eq!(read(&p)["agent"]["name"], "test");
    }

    #[tokio::test]
    async fn a_blocked_writer_keeps_the_last_of_many_writes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.yaml");
        let w = Persister::new(p.clone());
        w.start();
        // Stall the writer: hold its gate on another thread.
        let pending = w.pending.clone();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _gate = pending.gate.lock().unwrap();
            held_tx.send(()).unwrap();
            let _ = release_rx.recv();
        });
        held_rx.recv().unwrap();
        w.send("test", "k", "v0".into());
        // The writer task wakes and blocks on the gate.
        tokio::time::sleep(Duration::from_millis(50)).await;
        for i in 1..100 {
            w.send("test", "k", format!("v{i}"));
        }
        assert_eq!(
            *w.pending.entries.lock().unwrap(),
            vec![("test", "k", "v99".to_owned())]
        );
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        eventually(|| p.exists() && read(&p)["test"]["k"] == "v99").await;
    }

    #[test]
    fn flush_writes_pending_without_the_task() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.yaml");
        let w = Persister::new(p.clone());
        w.send("pilot", "avoid", "off".into());
        w.flush();
        assert_eq!(Settings::load(&p).pilot.avoid, AvoidMode::Off);
    }

    #[cfg(unix)]
    #[test]
    fn a_persist_keeps_the_config_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.yaml");
        std::fs::write(&p, "security:\n  api_key: k\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        write(&p, &[("pilot", "avoid", "off".into())]).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(read(&p)["security"]["api_key"], "k");
    }

    #[test]
    fn persists_racing_another_writer_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.yaml");
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..10 {
                    write(&p, &[("pilot", "seq", i.to_string())]).unwrap();
                }
            });
            s.spawn(|| {
                for i in 0..10 {
                    update_config(&p, |root| {
                        section(root, "other").insert(format!("k{i}").into(), i.into());
                        Ok(())
                    })
                    .unwrap();
                }
            });
        });
        let doc = read(&p);
        assert_eq!(doc["pilot"]["seq"], 9);
        assert_eq!(doc["other"].as_mapping().unwrap().len(), 10);
    }

    #[test]
    fn an_unparseable_config_is_an_error_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.yaml");
        std::fs::write(&p, "agent: [unclosed\n").unwrap();
        assert!(write(&p, &[("pilot", "avoid", "off".into())]).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "agent: [unclosed\n");
    }
}
