//! Runtime file paths for the WFB radio service. Run-directory files resolve
//! through `ados_protocol::paths` (`run_path`, or a typed accessor such as
//! `wfb_stats_json`, `hop_supervisor_json`, `wfb_cmd_sock`) so the
//! `ADOS_RUN_DIR` env override is honoured; `/etc/ados/wfb` keys are fixed.

/// Schema version of the `wfb-stats.json` sidecar. Both the drone radio and the
/// ground-station receiver write this file, so both reference this one const
/// (they must agree on the schema version). Bump when the field set changes
/// incompatibly; a reader compares it best-effort via
/// `ados_protocol::sidecar::check_sidecar_version` and reads anyway on a
/// mismatch. Kept in step with the registry in `contracts.toml`. Version 2
/// adds the ground station's per-adapter `adapters` list and `diversity` block.
pub const WFB_STATS_SIDECAR_VERSION: u16 = 3;

/// Schema version of the `hop-supervisor.json` sidecar. Written by both the
/// drone hop supervisor and the ground-station hop-follow persister, so both
/// reference this one const. Bump on an incompatible field-set change.
pub const HOP_SUPERVISOR_SIDECAR_VERSION: u16 = 1;

/// Persistent WFB key directory on Linux.
pub const WFB_KEY_DIR: &str = "/etc/ados/wfb";
/// The environment variable that relocates the WFB key directory.
pub const WFB_KEY_DIR_ENV: &str = "ADOS_WFB_KEY_DIR";
/// The canonical drone key shared with the ground station after bind (Linux).
pub const DRONE_KEY: &str = "/etc/drone.key";

/// The WFB key directory: `ADOS_WFB_KEY_DIR` when set and non-empty, else
/// [`WFB_KEY_DIR`] under the host's config root.
pub fn wfb_key_dir() -> std::path::PathBuf {
    std::env::var_os(WFB_KEY_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| ados_protocol::paths::resolve(WFB_KEY_DIR))
}

/// The local TX keypair (present ⟺ this node is WFB-paired).
pub fn wfb_tx_key() -> std::path::PathBuf {
    wfb_key_dir().join("tx.key")
}

/// The local RX key (decrypts the peer's transmissions).
pub fn wfb_rx_key() -> std::path::PathBuf {
    wfb_key_dir().join("rx.key")
}

/// The shared bind key: [`DRONE_KEY`] on Linux, `drone.key` under the host's
/// config root elsewhere.
pub fn drone_key() -> std::path::PathBuf {
    if cfg!(target_os = "linux") {
        std::path::PathBuf::from(DRONE_KEY)
    } else {
        ados_protocol::paths::etc_dir().join("drone.key")
    }
}

/// The wfb-ng key file size. A shared-key file of any other length is not a key.
pub const DRONE_KEY_BYTES: usize = 64;

/// What reading the shared bind key found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedKey {
    /// A whole key: the node is bound.
    Bound([u8; DRONE_KEY_BYTES]),
    /// No key file: the node has not been bound yet, and the planes that derive
    /// a key from it run on their published cold-start constant until it is.
    Absent,
    /// A key file exists but could not be read, or is not exactly
    /// [`DRONE_KEY_BYTES`] long (a half-written rewrite, a permissions fault).
    /// This is NOT the unbound case: falling back to the cold-start constant
    /// here would quietly downgrade a bound node to a key anyone can compute.
    Unavailable(String),
}

/// Read the shared key the bind protocol delivers byte-for-byte to both rigs.
///
/// Every plane that derives a symmetric key from the shared file (the presence
/// beacon, the hop announce, the swarm bus) reads it through here so they agree
/// on the rule: only a missing file means "unbound"; any other failure is
/// [`SharedKey::Unavailable`] and the caller must refuse to authenticate rather
/// than fall back.
pub fn load_shared_key_at(path: &std::path::Path) -> SharedKey {
    match std::fs::read(path) {
        Ok(bytes) => match <[u8; DRONE_KEY_BYTES]>::try_from(bytes.as_slice()) {
            Ok(key) => SharedKey::Bound(key),
            Err(_) => SharedKey::Unavailable(format!(
                "{} is {} bytes, expected {DRONE_KEY_BYTES}",
                path.display(),
                bytes.len()
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SharedKey::Absent,
        Err(e) => SharedKey::Unavailable(format!("{}: {e}", path.display())),
    }
}

/// [`load_shared_key_at`] on the canonical [`drone_key`] path.
pub fn load_shared_key() -> SharedKey {
    load_shared_key_at(&drone_key())
}

/// Return the path to a run-dir file, honouring the `ADOS_RUN_DIR` override
/// (`ados_protocol::paths::run_dir`).
pub fn run_path(name: &str) -> String {
    ados_protocol::paths::run_dir()
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// Atomic JSON write (`ados_protocol::sidecar::write_json_atomic`), so a crash
/// mid-write never leaves a truncated sidecar file.
pub fn write_sidecar(path: &str, value: &serde_json::Value) -> std::io::Result<()> {
    ados_protocol::sidecar::write_json_atomic(std::path::Path::new(path), value, 0o644)
}

/// Read the cross-process bind-liveness sentinel. Synchronous and cheap enough
/// to call from a hot loop without a socket round-trip.
///
/// Returns `obj["active"]` (coerced to bool) from `bind-state.json`, or `false`
/// on any error: file missing, unreadable, not valid JSON, not an object, or the
/// `active` key absent. The supervisor writes this file while a bind session
/// owns the radio adapter; the hop loop reads it to suppress channel changes
/// that would corrupt the bind key exchange.
pub fn read_bind_sentinel_active() -> bool {
    let path = run_path("bind-state.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    // Best-effort schema-drift signal: warn (never reject) when the sentinel was
    // written by an agent with a different schema version. The writer const lives
    // in the supervisor crate, so compare against the shared registry.
    let got = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
    if let Some(ours) = ados_protocol::contracts::sidecar_version("bind-state") {
        ados_protocol::sidecar::check_sidecar_version("bind-state", got, ours);
    }
    value
        .as_object()
        .and_then(|obj| obj.get("active"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Serialize tests that mutate the `ADOS_RUN_DIR` process-global env var.
/// Shared by every test module in the lib test binary (`paths`, the daemon
/// sidecar); compiled only for tests.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialize tests that mutate the `ADOS_RUN_DIR` process-global env var.
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    #[test]
    fn wfb_stats_sidecar_version_matches_registry() {
        // The per-file const and the sidecar registry are the two sources of
        // truth for this sidecar's schema version; a drift is caught here.
        assert_eq!(
            WFB_STATS_SIDECAR_VERSION,
            ados_protocol::contracts::sidecar_version("wfb-stats").unwrap()
        );
    }

    #[test]
    fn hop_supervisor_sidecar_version_matches_registry() {
        assert_eq!(
            HOP_SUPERVISOR_SIDECAR_VERSION,
            ados_protocol::contracts::sidecar_version("hop-supervisor").unwrap()
        );
    }

    #[test]
    fn bind_sentinel_missing_file_is_false() {
        let _g = env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ADOS_RUN_DIR", dir.path());
        // No bind-state.json written → false.
        assert!(!read_bind_sentinel_active());
        std::env::remove_var("ADOS_RUN_DIR");
    }

    #[test]
    fn bind_sentinel_active_true_reads_true() {
        let _g = env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ADOS_RUN_DIR", dir.path());
        std::fs::write(dir.path().join("bind-state.json"), r#"{"active": true}"#).unwrap();
        assert!(read_bind_sentinel_active());
        std::env::remove_var("ADOS_RUN_DIR");
    }

    #[test]
    fn bind_sentinel_active_false_reads_false() {
        let _g = env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ADOS_RUN_DIR", dir.path());
        std::fs::write(dir.path().join("bind-state.json"), r#"{"active": false}"#).unwrap();
        assert!(!read_bind_sentinel_active());
        std::env::remove_var("ADOS_RUN_DIR");
    }

    #[test]
    fn bind_sentinel_garbled_json_is_false() {
        let _g = env_guard();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("ADOS_RUN_DIR", dir.path());
        std::fs::write(dir.path().join("bind-state.json"), "not json at all").unwrap();
        assert!(!read_bind_sentinel_active());
        // A non-object (a bare array) is also false.
        std::fs::write(dir.path().join("bind-state.json"), "[1, 2, 3]").unwrap();
        assert!(!read_bind_sentinel_active());
        // An object missing the active key is false.
        std::fs::write(dir.path().join("bind-state.json"), r#"{"other": 1}"#).unwrap();
        assert!(!read_bind_sentinel_active());
        std::env::remove_var("ADOS_RUN_DIR");
    }

    #[test]
    fn only_a_missing_key_file_reads_as_unbound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drone.key");
        assert_eq!(load_shared_key_at(&path), SharedKey::Absent);
        std::fs::write(&path, [7u8; DRONE_KEY_BYTES]).unwrap();
        assert_eq!(
            load_shared_key_at(&path),
            SharedKey::Bound([7u8; DRONE_KEY_BYTES])
        );
        // A half-written rewrite is not the unbound state.
        std::fs::write(&path, [7u8; 10]).unwrap();
        assert!(matches!(
            load_shared_key_at(&path),
            SharedKey::Unavailable(_)
        ));
        // Nor is a path that cannot be read as a file.
        assert!(matches!(
            load_shared_key_at(dir.path()),
            SharedKey::Unavailable(_)
        ));
    }
}
