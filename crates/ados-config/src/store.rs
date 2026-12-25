//! The one writer for the node's config document (`/etc/ados/config.yaml`).
//!
//! Every process that changes the document goes through this module: the
//! control surface, the supervisor's bind, the ground station's pairing, the
//! pilot and the installer. The document is co-owned (each of them, and the
//! Python agent, reads keys the others never touch) and it carries secrets
//! (the MQTT password, the API key, the HMAC secret, the AP passphrase), so a
//! write follows one contract, the same one the Python `update_config` follows:
//!
//! - **Serialised.** The read, the mutation and the write all happen inside one
//!   exclusive `flock` on the shared lock file, taken with a bounded wait. A
//!   write never proceeds without the lock: two unsynchronised read-modify-write
//!   cycles do not corrupt the file (the rename is atomic), they lose an update.
//! - **A merge, never a replace.** The on-disk mapping is read inside the lock
//!   and the caller mutates it in place, so every key the caller does not know
//!   about round-trips.
//! - **Never over a document it could not read.** An absent or empty file is an
//!   empty mapping. Any other read failure (EIO, invalid UTF-8), a parse failure
//!   (including a duplicate key a hand edit left behind), or a non-mapping root
//!   refuses the write: writing then would truncate whatever the operator has.
//! - **Owner-only.** The replacement is created `0600` with `create_new`,
//!   fsynced, renamed over the target, and the directory is fsynced, so the file
//!   is never world-readable, not even for the instant between create and rename.
//! - **Explicit outcome.** A mutation that changes nothing writes nothing, and
//!   the caller learns whether bytes landed. Every failure is a typed error.
//!
//! [`update_config`] edits the parsed mapping. [`update_config_text`] edits the
//! text, for the installer's line-level edits that keep comments and layout.
//! [`replace_config`] puts back a saved copy.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_norway::{Mapping, Value as Yaml};

/// How long a writer waits for the lock before giving up. A holder keeps it only
/// for a YAML serialise plus an atomic rename, so reaching this bound means a
/// writer is stuck; the same bound the Python writer uses.
pub const WRITE_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// The mode the config document is written with. It carries secrets.
pub const CONFIG_MODE: u32 = 0o600;

const LOCK_POLL: Duration = Duration::from_millis(20);

/// Why a config write did not land. Nothing was written in any of these cases.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigWriteError {
    /// The lock could not be taken (contention past the bound, or the lock file
    /// could not be opened).
    #[error("config lock {path} unavailable: {reason}")]
    Lock { path: String, reason: String },
    /// The document exists but could not be read.
    #[error("{path} is unreadable: {reason}")]
    Read { path: String, reason: String },
    /// The document was read but is not a YAML mapping this writer can merge into.
    #[error("{path} is unparseable: {reason}")]
    Parse { path: String, reason: String },
    /// The caller's mutation refused the change.
    #[error("config update refused: {0}")]
    Mutate(String),
    /// The merged document could not be serialised.
    #[error("config is not serialisable: {0}")]
    Serialize(String),
    /// Creating, writing, syncing or renaming the replacement failed.
    #[error("writing {path} failed: {reason}")]
    Write { path: String, reason: String },
}

/// A landed (or deliberately skipped) config write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWrite<T> {
    /// Whatever the mutation returned.
    pub value: T,
    /// Whether bytes reached the file. `false` when the document already said
    /// what the caller asked for.
    pub wrote: bool,
}

/// The flock serialising every rewrite of the canonical config document, under
/// the run directory. A lock only one participant takes is not a lock.
pub fn config_lock_path() -> PathBuf {
    ados_protocol::paths::run_path("config.yaml.lock")
}

/// The lock file guarding `config_path`: the shared node lock for the canonical
/// document, a sibling `<name>.lock` for any other path (a test fixture, a
/// staging copy), so a non-canonical write neither contends on nor is serialised
/// by the node's. Same resolution as the Python writer's `_lock_path_for`.
pub fn lock_path_for(config_path: &Path) -> PathBuf {
    if config_path == ados_protocol::paths::config_path() {
        return config_lock_path();
    }
    let mut name = config_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".lock");
    config_path.with_file_name(name)
}

/// Apply `mutate` to the on-disk config mapping, atomically, under the lock.
///
/// `mutate` edits the mapping in place and may add, change or remove keys. An
/// `Err` from it aborts the write. See the module docs for the full contract.
pub fn update_config<T>(
    config_path: &Path,
    mutate: impl FnOnce(&mut Mapping) -> Result<T, String>,
) -> Result<ConfigWrite<T>, ConfigWriteError> {
    locked(config_path, WRITE_LOCK_TIMEOUT, || {
        let mut root = load_mapping(config_path)?;
        let before = root.clone();
        let value = mutate(&mut root).map_err(ConfigWriteError::Mutate)?;
        if root == before {
            return Ok(ConfigWrite {
                value,
                wrote: false,
            });
        }
        let body = serde_norway::to_string(&Yaml::Mapping(root))
            .map_err(|e| ConfigWriteError::Serialize(e.to_string()))?;
        write_owner_only(config_path, body.as_bytes())?;
        Ok(ConfigWrite { value, wrote: true })
    })
}

/// Edit the config document as text, atomically, under the lock.
///
/// `edit` receives the current text (`None` when there is no file) and returns
/// the replacement, or `None` to leave the file alone. A replacement that is not
/// a YAML mapping is refused. Returns whether bytes landed.
pub fn update_config_text(
    config_path: &Path,
    edit: impl FnOnce(Option<&str>) -> Result<Option<String>, String>,
) -> Result<bool, ConfigWriteError> {
    locked(config_path, WRITE_LOCK_TIMEOUT, || {
        let current = read_text(config_path)?;
        let Some(updated) = edit(current.as_deref()).map_err(ConfigWriteError::Mutate)? else {
            return Ok(false);
        };
        if current.as_deref() == Some(updated.as_str()) {
            return Ok(false);
        }
        parse_mapping(config_path, &updated)?;
        write_owner_only(config_path, updated.as_bytes())?;
        Ok(true)
    })
}

/// Put `body`, a saved copy of the document, back in place under the lock,
/// whatever the document holds now.
pub fn replace_config(config_path: &Path, body: &[u8]) -> Result<(), ConfigWriteError> {
    locked(config_path, WRITE_LOCK_TIMEOUT, || {
        write_owner_only(config_path, body)
    })
}

/// Run `work` holding the lock of `config_path`.
///
/// This can wait up to `timeout` on another writer and then fsyncs, all
/// synchronously, and async tasks call it. On a multi-thread runtime the wait is
/// declared blocking (the scheduler moves this worker's other tasks elsewhere)
/// rather than freezing a worker the other tasks share. Outside a runtime, or on
/// a current-thread one, it simply runs.
fn locked<T>(
    config_path: &Path,
    timeout: Duration,
    work: impl FnOnce() -> Result<T, ConfigWriteError>,
) -> Result<T, ConfigWriteError> {
    let run = || {
        if let Some(parent) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| write_error(config_path, &e))?;
        }
        let _lock = acquire_lock(&lock_path_for(config_path), timeout)?;
        work()
    };
    let on_multi_thread = tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    if on_multi_thread {
        tokio::task::block_in_place(run)
    } else {
        run()
    }
}

fn write_error(path: &Path, e: &std::io::Error) -> ConfigWriteError {
    ConfigWriteError::Write {
        path: path.display().to_string(),
        reason: e.to_string(),
    }
}

/// The document's text, `None` when there is no file.
fn read_text(path: &Path) -> Result<Option<String>, ConfigWriteError> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ConfigWriteError::Read {
            path: path.display().to_string(),
            reason: e.to_string(),
        }),
    }
}

/// Read the document for a write; an absent file is an empty mapping.
fn load_mapping(path: &Path) -> Result<Mapping, ConfigWriteError> {
    match read_text(path)? {
        Some(text) => parse_mapping(path, &text),
        None => Ok(Mapping::new()),
    }
}

/// Parse the document. Empty text or a bare YAML null is an empty mapping;
/// anything else that is not a mapping is refused.
fn parse_mapping(path: &Path, text: &str) -> Result<Mapping, ConfigWriteError> {
    let refused = |reason: String| ConfigWriteError::Parse {
        path: path.display().to_string(),
        reason,
    };
    if text.trim().is_empty() {
        return Ok(Mapping::new());
    }
    match serde_norway::from_str::<Yaml>(text) {
        Ok(Yaml::Mapping(m)) => Ok(m),
        Ok(Yaml::Null) => Ok(Mapping::new()),
        Ok(_) => Err(refused("the document root is not a mapping".to_string())),
        Err(e) => Err(refused(e.to_string())),
    }
}

/// Take the exclusive lock, polling the non-blocking form until `timeout` (a
/// blocking `flock` cannot be given a deadline). The lock releases when the
/// returned file is dropped.
fn acquire_lock(lock_path: &Path, timeout: Duration) -> Result<File, ConfigWriteError> {
    let err = |reason: String| ConfigWriteError::Lock {
        path: lock_path.display().to_string(),
        reason,
    };
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| err(e.to_string()))?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true)
        .create(true)
        // A lock target only; never truncate it.
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let file = opts.open(lock_path).map_err(|e| err(e.to_string()))?;

    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(err(format!(
                        "another writer held it for {}s",
                        timeout.as_secs_f32()
                    )));
                }
                std::thread::sleep(LOCK_POLL);
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(err(e.to_string())),
        }
    }
}

/// Replace `path` with `body`, owner-only: a `create_new` temp sibling at
/// [`CONFIG_MODE`], fsynced, renamed over the target, then the directory fsynced
/// so the rename itself is durable.
fn write_owner_only(path: &Path, body: &[u8]) -> Result<(), ConfigWriteError> {
    replace_file(path, body).map_err(|e| write_error(path, &e))
}

fn replace_file(path: &Path, body: &[u8]) -> std::io::Result<()> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config".to_string());
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));

    let written = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(CONFIG_MODE);
        }
        let mut f = opts.open(&tmp)?;
        // The create mode is filtered by the umask; set it outright.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            f.set_permissions(std::fs::Permissions::from_mode(CONFIG_MODE))?;
        }
        f.write_all(body)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // A directory cannot be opened as a file off Unix; there is nothing to sync.
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// Get (creating) the mapping at `key` under `parent`. A value there that is not
/// a mapping is replaced with an empty one, the same way the Python writer's
/// section helper treats a malformed section.
pub fn section<'a>(parent: &'a mut Mapping, key: &str) -> &'a mut Mapping {
    let node = parent
        .entry(Yaml::String(key.to_string()))
        .or_insert_with(|| Yaml::Mapping(Mapping::new()));
    if !node.is_mapping() {
        *node = Yaml::Mapping(Mapping::new());
    }
    match node {
        Yaml::Mapping(m) => m,
        _ => unreachable!("the node was just made a mapping"),
    }
}

/// [`section`] along a path of keys (`["video", "wfb"]`).
pub fn section_path<'a>(root: &'a mut Mapping, keys: &[&str]) -> &'a mut Mapping {
    keys.iter().fold(root, |map, key| section(map, key))
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
