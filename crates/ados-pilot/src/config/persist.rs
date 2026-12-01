//! Pilot choices written into `config.yaml` by one writer task. Writes
//! coalesce per `section.key` as they are queued, so a stalled disk replaces
//! a pending value rather than dropping the newest one. Each batch goes
//! through a unique temp file that is synced before the rename, and the
//! directory is synced after it, so a crash leaves the old file or the new
//! one, never a torn one.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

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

/// Distinguishes temp files of writes within one process.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// Write every `section.key = value` of `entries` into the YAML config,
/// preserving every other key.
pub fn write(path: &Path, entries: &[Entry]) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let mut doc: serde_norway::Value = if text.trim().is_empty() {
        serde_norway::Value::Mapping(Default::default())
    } else {
        serde_norway::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?
    };
    let root = doc.as_mapping_mut().ok_or("config root is not a mapping")?;
    for (section, key, value) in entries {
        let entry = root
            .entry(serde_norway::Value::from(*section))
            .or_insert_with(|| serde_norway::Value::Mapping(Default::default()));
        if !entry.is_mapping() {
            *entry = serde_norway::Value::Mapping(Default::default());
        }
        if let Some(m) = entry.as_mapping_mut() {
            // Integer-valued keys (the RC slot) are written as numbers.
            let v = value
                .parse::<i64>()
                .map(serde_norway::Value::from)
                .unwrap_or_else(|_| serde_norway::Value::from(value.as_str()));
            m.insert(serde_norway::Value::from(*key), v);
        }
    }
    let out = serde_norway::to_string(&doc).map_err(|e| e.to_string())?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".pilot-tmp.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp);
    let synced = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(out.as_bytes())?;
        f.sync_all()
    });
    if let Err(e) = synced.and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", path.display()));
    }
    sync_parent(path)
}

/// Flush the rename to disk through the parent directory.
#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), String> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| format!("sync {}: {e}", dir.display()))
}

/// A directory cannot be opened as a file on non-unix hosts; the rename is
/// the durability point there.
#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> Result<(), String> {
    Ok(())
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
        // No temp file is left behind.
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("config.yaml")]);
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
}
