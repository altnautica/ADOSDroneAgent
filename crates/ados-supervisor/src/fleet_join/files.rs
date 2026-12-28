//! The files a join lives in, and taking the one an operator left on the boot
//! partition.

use std::io;
use std::path::{Path, PathBuf};

use ados_protocol::fleet_join::{
    secret_digest, FleetMembership, JoinFile, JoinStatus, BOOT_FILE, MEMBERSHIP_FILE, PENDING_FILE,
    REGISTERED_KEY_FILE,
};

/// Where each file is.
#[derive(Debug, Clone)]
pub struct JoinPaths {
    /// The join file an operator copied to the boot partition.
    pub boot: PathBuf,
    /// The join being worked on.
    pub pending: PathBuf,
    /// The key registered with the ground station.
    pub key: PathBuf,
    /// The secret a ground station gave this drone over the radio.
    pub relay_secret: PathBuf,
    pub membership: PathBuf,
    pub pairing: PathBuf,
    pub config: PathBuf,
    /// The published status.
    pub status: PathBuf,
}

impl JoinPaths {
    /// The paths of the running node.
    pub fn live() -> Self {
        Self {
            boot: PathBuf::from(BOOT_FILE),
            pending: PathBuf::from(PENDING_FILE),
            key: PathBuf::from(REGISTERED_KEY_FILE),
            relay_secret: PathBuf::from(ados_protocol::relay_ticket::RELAY_SECRET_PATH),
            membership: PathBuf::from(MEMBERSHIP_FILE),
            pairing: PathBuf::from(ados_control_core::pairing_store::PAIRING_JSON),
            config: ados_protocol::paths::config_path(),
            status: ados_protocol::paths::fleet_join_json(),
        }
    }
}

/// Move the join file on the boot partition to the pending place. `Err` names
/// why a file that is there cannot be used; it stays for the operator to see.
///
/// The copy on the boot partition is deleted once the pending one is written.
/// Where that partition is read-only it cannot be, so a file this drone has
/// joined with already is recognised by its token and left alone.
pub fn take_boot_file(paths: &JoinPaths) -> Result<(), String> {
    let file = match JoinFile::read(&paths.boot) {
        Ok(file) => file,
        Err(_) if !paths.boot.exists() => return Ok(()),
        Err(why) => return Err(format!("{why}. Copy a new one to the drone.")),
    };
    let used = FleetMembership::load(&paths.membership)
        .is_some_and(|m| m.token_digest == secret_digest(&file.token));
    if !used {
        file.store(&paths.pending)
            .map_err(|e| format!("the join file cannot be kept: {e}"))?;
        tracing::info!(file = ?file, "fleet_join_file_taken");
    }
    if let Err(e) = remove(&paths.boot) {
        tracing::warn!(
            path = %paths.boot.display(), error = %e,
            "fleet_join_file_left_on_boot_partition"
        );
    }
    Ok(())
}

/// Remove `path`; one that is not there is removed.
pub fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The key in `path`, `None` when there is none.
pub fn read_key(path: &Path) -> Option<String> {
    let key = std::fs::read_to_string(path).ok()?;
    let key = key.trim();
    (!key.is_empty()).then(|| key.to_string())
}

/// Keep `key` at `path`, readable by its owner alone.
pub fn store_key(path: &Path, key: &str) -> Result<(), String> {
    if read_key(path).as_deref() == Some(key) {
        return Ok(());
    }
    ados_protocol::sidecar::write_atomic(path, key.as_bytes(), 0o600)
        .map_err(|e| format!("The pairing key could not be saved: {e}"))
}

/// Publish `status`, or withdraw it when there is no join to speak of.
pub fn publish_status(path: &Path, status: Option<&JoinStatus>) {
    let done = match status {
        Some(status) => ados_protocol::sidecar::write_json_atomic(path, status, 0o644),
        None => remove(path),
    };
    if let Err(e) = done {
        tracing::warn!(path = %path.display(), error = %e, "fleet_join_status_write_failed");
    }
}
