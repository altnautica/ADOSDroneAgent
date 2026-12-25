//! Runtime file paths for the WFB radio service. Run-directory files resolve
//! through `ados_protocol::paths` (`run_path`, or a typed accessor such as
//! `wfb_stats_json`, `hop_supervisor_json`, `wfb_cmd_sock`) so the
//! `ADOS_RUN_DIR` env override is honoured. The link keys' places are
//! [`ados_link_model::keys`].

/// Schema version of the `wfb-stats.json` sidecar. Both the drone radio and the
/// ground-station receiver write this file, so both reference this one const
/// (they must agree on the schema version). Bump when the field set changes
/// incompatibly; a reader compares it best-effort via
/// `ados_protocol::sidecar::check_sidecar_version` and reads anyway on a
/// mismatch. Kept in step with the registry in `contracts.toml`. Version 2
/// adds the ground station's per-adapter `adapters` list and `diversity` block;
/// version 4 names a linked ground station's state `connected` and writes the
/// posture as one `reg_posture` object on both ends.
pub const WFB_STATS_SIDECAR_VERSION: u16 = 4;

/// Schema version of the `hop-supervisor.json` sidecar. Written by both the
/// drone hop supervisor and the ground-station hop-follow persister, so both
/// reference this one const. Bump on an incompatible field-set change.
pub const HOP_SUPERVISOR_SIDECAR_VERSION: u16 = 1;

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

/// Serialize tests that mutate the `ADOS_RUN_DIR` process-global env var.
/// Shared by the test modules that do; compiled only for tests.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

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
}
