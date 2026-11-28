//! The local reach constants and the sidecar writer for the config-tunnel
//! service. Runtime paths come from `ados_protocol::paths`
//! (`tunnel_config_json()`, `tunnel_config_cmd_sock()`), which honour the
//! `ADOS_RUN_DIR` override.

/// Schema version of the `tunnel-config.json` sidecar (its `v` field). Kept in
/// step with the registry in `contracts.toml`; bump both together.
pub const TUNNEL_CONFIG_SIDECAR_VERSION: u16 = 1;

/// The local config surface the drone-side terminator proxies to: the native
/// front on `:8080`, which serves `/api/config` itself; an on-box loopback
/// caller is trusted (no key). Fixed and
/// restricted: the terminator only ever calls this exact URL, never an
/// arbitrary reassembled path, so the channel can never become a general
/// command proxy over the radio.
pub const LOCAL_CONFIG_BASE_URL: &str = "http://127.0.0.1:8080";

/// Atomic JSON write (`ados_protocol::sidecar::write_json_atomic`), so a crash
/// mid-write never leaves a truncated sidecar file.
pub fn write_sidecar(path: &std::path::Path, value: &serde_json::Value) -> std::io::Result<()> {
    ados_protocol::sidecar::write_json_atomic(path, value, 0o644)
}

#[cfg(test)]
pub(crate) fn test_env_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_version_matches_registry() {
        assert_eq!(
            TUNNEL_CONFIG_SIDECAR_VERSION,
            ados_protocol::contracts::sidecar_version("tunnel-config").unwrap()
        );
    }

    #[test]
    fn write_sidecar_is_atomic_and_readable() {
        let _g = test_env_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tunnel-config.json");
        write_sidecar(&path, &serde_json::json!({"v": 1})).unwrap();
        let body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(body["v"], 1);
        assert!(!dir.path().join("tunnel-config.json.tmp").exists());
    }
}
