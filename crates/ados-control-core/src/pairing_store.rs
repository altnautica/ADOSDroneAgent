//! The pairing-state document on disk (`/etc/ados/pairing.json`).
//!
//! The pairing-info route reads the pair fields out of this file, and the
//! claim/unpair handlers WRITE it. The auth gate already reads it for the
//! `paired` + `api_key` posture (see [`crate::auth`]); this module carries the
//! richer read (`owner_id`, `paired_at`) plus the claim/unpair writers:
//!
//! - **claim**: on an UNPAIRED agent, mint a fresh key and write `paired:true`,
//!   `api_key`, `owner_id` and `paired_at`. The written object carries exactly
//!   those four keys in that order; any other key a previous writer
//!   left in the file is dropped. On an ALREADY-PAIRED agent the claim is
//!   idempotent — it returns the live `api_key` unchanged and does not rewrite
//!   or rotate: rotating on re-claim would silently lock out every client
//!   already holding the key. A key change is an explicit unpair-then-claim.
//! - **pair with**: the supervisor writes the same object once a ground station
//!   has registered this node over its hotspot, with the key the node gave it.
//! - **unpair**: write an empty object `{}`.
//!
//! Both writes are atomic (temp sibling + fsync + rename) and 0600.
//!
//! ## One writer at a time
//!
//! Every writer holds [`lock_writers`] across its read-check-write: a
//! process-wide async mutex plus an exclusive `flock` on the sibling
//! `pairing.json.lock`. Without it two concurrent
//! claims each minted and returned a different key.

use std::path::Path;

mod claim;

pub use claim::claim;
pub use claim::pair_with;
pub use claim::ClaimError;
pub use claim::ClaimOutcome;

/// Canonical pairing-state path. Mirrors `PAIRING_JSON`. The crate's auth reader
/// resolves the same file (its own `DEFAULT_PAIRING_PATH`); the daemon passes the
/// resolved path to both so they agree.
pub const PAIRING_JSON: &str = "/etc/ados/pairing.json";

/// The number of random bytes behind a generated API key.
const API_KEY_RANDOM_BYTES: usize = 32;

/// How long a writer waits for another writer's lock. A holder keeps it for one
/// read plus one atomic write.
const WRITE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Serialises this process's writers before they contend on the file lock, so
/// two requests in one process queue rather than poll.
static PROCESS_WRITERS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The lock file guarding `pairing_json`: the sibling `<name>.lock`.
pub fn lock_path_for(pairing_json: &Path) -> std::path::PathBuf {
    let mut name = pairing_json
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".lock");
    pairing_json.with_file_name(name)
}

/// Held while a writer reads, checks and rewrites `pairing.json`. Dropping it
/// releases both locks.
pub struct WriterLock {
    _process: tokio::sync::MutexGuard<'static, ()>,
    _file: std::fs::File,
}

/// Take the pairing write lock for `pairing_json`.
pub async fn lock_writers(pairing_json: &Path) -> std::io::Result<WriterLock> {
    let process = PROCESS_WRITERS.lock().await;
    let lock_path = lock_path_for(pairing_json);
    let file = tokio::task::spawn_blocking(move || acquire_file_lock(&lock_path))
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))??;
    Ok(WriterLock {
        _process: process,
        _file: file,
    })
}

/// The exclusive `flock`, polled until [`WRITE_LOCK_TIMEOUT`] (a blocking
/// `flock` cannot be given a deadline).
fn acquire_file_lock(lock_path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let file = opts.open(lock_path)?;
    let deadline = std::time::Instant::now() + WRITE_LOCK_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("{} held by another writer", lock_path.display()),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// The read view of the pairing document the pairing-info route projects. Only
/// the pair fields the route surfaces are typed; every other key is
/// tolerated. An absent file reads as the all-`None` unpaired default; an
/// unreadable or malformed one is an error ([`PairingDoc::read`]), never the
/// unpaired default, because "unpaired" is what lets anyone on the LAN claim a
/// fresh key.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct PairingDoc {
    #[serde(default)]
    pub paired: bool,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(default)]
    pub paired_at: Option<f64>,
}

impl PairingDoc {
    /// Read the current document from `path`. An absent file is the unpaired
    /// default; any other read failure, a parse failure, or `paired:true` with
    /// no key is an error carrying the reason.
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if !value.is_object() {
            return Err(format!("{}: not a JSON object", path.display()));
        }
        let doc: Self =
            serde_json::from_value(value).map_err(|e| format!("{}: {e}", path.display()))?;
        if doc.paired && doc.api_key.as_deref().unwrap_or("").is_empty() {
            return Err(format!("{}: paired with no key", path.display()));
        }
        Ok(doc)
    }

    /// Whether the agent is paired.
    pub fn is_paired(&self) -> bool {
        self.paired
    }

    /// The `owner_id` the pairing-info route reports — only when paired, matching
    /// the Python `get_info()`, which omits it (returns `None`) while unpaired.
    pub fn info_owner_id(&self) -> Option<String> {
        if self.paired {
            self.owner_id.clone()
        } else {
            None
        }
    }

    /// The `paired_at` the pairing-info route reports — only when paired.
    pub fn info_paired_at(&self) -> Option<f64> {
        if self.paired {
            self.paired_at
        } else {
            None
        }
    }
}

/// Generate a secure API key, matching `PairingManager.generate_api_key`:
/// `"ados_"` + url-safe base64 (no padding) of 32 random bytes. The encoding,
/// length, and prefix match `secrets.token_urlsafe(32)` byte-for-byte in format
/// (the random bytes differ, as they do between any two Python calls).
///
/// Fails closed: a `getrandom` error propagates rather than emitting a key over a
/// fixed/all-zero buffer. A predictable api_key is a credential leak (the LAN
/// claim returns it to the operator and the agent trusts it forever), so the
/// caller surfaces the error rather than shipping a guessable key.
pub fn generate_api_key() -> Result<String, getrandom::Error> {
    use base64::Engine as _;
    let mut bytes = [0u8; API_KEY_RANDOM_BYTES];
    getrandom::fill(&mut bytes)?;
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    Ok(format!("ados_{body}"))
}

/// Clear pairing state, mirroring `PairingManager.unpair`: write an empty object
/// `{}`. The Python writer resets the in-memory state to `{}` then saves, so the
/// on-disk result is the two-byte `{}` (pretty-printed by `json.dumps(..,
/// indent=2)`, which still emits `{}` for an empty dict).
///
/// The relay peer secret belongs to the pairing it was offered under, so it is
/// removed too: the next ground station's offer must be accepted, and the
/// previous holder's relay tickets must stop verifying.
pub fn unpair(path: &Path, relay_secret: &Path) -> std::io::Result<()> {
    clear(path)?;
    remove_relay_secret(relay_secret)
}

/// Clear the pairing alone. For a node whose relay secret belongs to another
/// ground station than the one it is paired to.
pub fn clear(path: &Path) -> std::io::Result<()> {
    ados_protocol::sidecar::write_atomic(path, b"{}", 0o600)
}

/// Remove the relay peer secret. Absent is success.
pub fn remove_relay_secret(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests;
