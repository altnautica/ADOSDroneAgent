//! Whether a radio bind owns the adapter right now, as the supervisor states it
//! in the `bind-state` sidecar.

use std::path::Path;

use serde_json::Value;

/// Schema version of the `bind-state.json` sidecar. Bump on an incompatible
/// field-set change; kept in step with the registry in `contracts.toml`.
pub const BIND_STATE_SIDECAR_VERSION: u16 = 1;

/// Whether a bind session is active. While one is, no other process may touch
/// the adapter: a channel change would corrupt the key exchange. Cheap enough
/// for a hot loop.
pub fn bind_active() -> bool {
    bind_active_at(&ados_protocol::paths::bind_state_json())
}

/// [`bind_active`] on an explicit sidecar path. `false` when the file is
/// missing, unreadable or not an object with a true `active`.
pub fn bind_active_at(path: &Path) -> bool {
    let Some(value) = ados_protocol::sidecar::read_fresh_from::<Value>(
        path,
        "bind-state",
        std::time::SystemTime::now(),
    )
    .fresh() else {
        return false;
    };
    // Best-effort schema-drift signal: a sidecar of another agent version warns
    // and is read anyway.
    let got = value.get("version").and_then(Value::as_u64).unwrap_or(0) as u16;
    ados_protocol::sidecar::check_sidecar_version("bind-state", got, BIND_STATE_SIDECAR_VERSION);
    value
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_readable_true_active_flag_is_an_active_bind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bind-state.json");
        assert!(!bind_active_at(&path), "no sidecar");
        for (body, active) in [
            (r#"{"active": true}"#, true),
            (r#"{"active": false}"#, false),
            ("not json at all", false),
            ("[1, 2, 3]", false),
            (r#"{"other": 1}"#, false),
        ] {
            std::fs::write(&path, body).unwrap();
            assert_eq!(bind_active_at(&path), active, "{body}");
        }
    }

    #[test]
    fn the_sidecar_version_matches_the_registry() {
        assert_eq!(
            BIND_STATE_SIDECAR_VERSION,
            ados_protocol::contracts::sidecar_version("bind-state").unwrap()
        );
    }
}
