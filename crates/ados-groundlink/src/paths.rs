//! Runtime file paths for the ground-station data-plane. Live state lives under
//! the run directory and resolves through `ados_protocol::paths` (a typed
//! accessor such as `mesh_state_json` / `hop_supervisor_json`, or [`run_path`]
//! for an unregistered name like `mesh-events.jsonl`, `pair-events.jsonl` or
//! `wfb-locked-channel`); the agent config resolves through
//! `ados_protocol::paths::config_path`. Persistent mesh material lives under
//! `/etc/ados/mesh`.

/// The setup-complete sentinel. Dropped on a successful pair so the captive DNS
/// redirect stands down. Persistent (under `/var/lib/ados`), mode 0644.
pub const SETUP_COMPLETE_PATH: &str = "/var/lib/ados/setup-complete";

/// The hotspot passphrase file. Wiped on factory-reset so the AP owner
/// (`ados-net`) regenerates a fresh key on the next boot.
pub const AP_PASSPHRASE_PATH: &str = "/etc/ados/ap-passphrase";

// ---------------------------------------------------------------------------
// Persistent mesh directory: /etc/ados/mesh/
// ---------------------------------------------------------------------------

/// Persistent mesh directory: identity, pre-shared key, role, and the sentinels
/// the mesh manager reads on boot.
pub const MESH_DIR: &str = "/etc/ados/mesh";
/// Mesh identity (stable per-node id).
pub const MESH_ID_PATH: &str = "/etc/ados/mesh/id";
/// Mesh pre-shared key.
pub const MESH_PSK_PATH: &str = "/etc/ados/mesh/psk.key";
/// Mesh role sentinel (`direct` / `relay` / `receiver`).
pub const MESH_ROLE_PATH: &str = "/etc/ados/mesh/role";
/// Elected cloud-gateway record.
pub const MESH_GATEWAY_JSON: &str = "/etc/ados/mesh/gateway.json";
/// Receiver-discovery record.
pub const MESH_RECEIVER_JSON: &str = "/etc/ados/mesh/receiver.json";
/// Revoked-invite list: membership tokens the node refuses to honour.
pub const MESH_REVOCATIONS_JSON: &str = "/etc/ados/mesh/revocations.json";

/// Return the path to a run-dir file, honouring the `ADOS_RUN_DIR` override
/// (`ados_protocol::paths::run_dir`) so tests (and a non-root dev host) can
/// redirect the tmpfs layout.
pub fn run_path(name: &str) -> String {
    ados_protocol::paths::run_dir()
        .join(name)
        .to_string_lossy()
        .into_owned()
}
