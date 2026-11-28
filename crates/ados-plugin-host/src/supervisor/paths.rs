//! The filesystem layout the supervisor writes to, and its environment
//! resolution.

use super::*;

/// Filesystem + unit-dir layout the controller writes to. Tests point these at
/// a tempdir so the install path runs end-to-end without touching the host.
#[derive(Debug, Clone)]
pub struct Paths {
    /// Unpacked plugin trees (`ADOS_PLUGIN_INSTALL_DIR`).
    pub install_dir: PathBuf,
    /// Where the service backend writes unit files or property lists
    /// (`ADOS_PLUGIN_UNIT_DIR`).
    pub unit_dir: PathBuf,
    /// The install-state file (`ADOS_PLUGIN_STATE`).
    pub state_path: PathBuf,
    /// Plugin append logs (`ADOS_PLUGIN_LOG_DIR`).
    pub log_dir: PathBuf,
    /// The plugin host's control dir, where its root-only control socket lives
    /// (`ADOS_PLUGIN_HOST_DIR`). The controller reaches the live daemon through
    /// it after a grant or revoke, so a permission change is effective
    /// immediately rather than at the next daemon restart.
    pub control_dir: PathBuf,
    /// The loopback-guard verdict sidecar the plugin-host daemon writes at
    /// startup. A `network.outbound` grant needs it to read active.
    pub loopback_guard_state: PathBuf,
    /// The per-plugin socket and token-file dir (`ADOS_PLUGIN_SOCKET_DIR`).
    pub socket_dir: PathBuf,
    /// The persisted capability-token issuer secret
    /// (`ADOS_PLUGIN_TOKEN_SECRET`).
    pub token_secret: PathBuf,
    /// The shared Python plugin runner (`ADOS_PLUGIN_RUNNER`).
    pub runner: PathBuf,
    /// The agent run dir (`ADOS_RUN_DIR`), holding each HTTP plugin's socket
    /// dir under `plugin-http/`.
    pub run_dir: PathBuf,
    /// Each plugin's persistent data dir lives at `<data_root>/<id>`
    /// (`ADOS_PLUGIN_DATA_DIR_ROOT`).
    pub data_root: PathBuf,
    /// This node's device id, which places a plugin's per-drone data dir
    /// (`ADOS_DEVICE_ID_PATH`).
    pub device_id_file: PathBuf,
    /// The sim-clock relay plugins follow (`ADOS_CLOCK_FEED`), on a node
    /// whose config sets `simulation.clock: sim`; `None` on wall time.
    pub clock_feed: Option<PathBuf>,
}

impl Paths {
    /// The layout this process runs with: each path from its environment
    /// variable, else the FHS default an SBC install uses. A per-user install
    /// (the macOS workstation) sets every variable to a path under its home.
    pub fn from_env() -> Self {
        fn env_path(key: &str, default: impl Into<PathBuf>) -> PathBuf {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| default.into())
        }
        let run_dir = ados_protocol::paths::run_dir();
        Paths {
            install_dir: env_path("ADOS_PLUGIN_INSTALL_DIR", PLUGINS_INSTALL_DIR),
            unit_dir: env_path("ADOS_PLUGIN_UNIT_DIR", PLUGIN_UNIT_DIR),
            state_path: env_path("ADOS_PLUGIN_STATE", state::PLUGIN_STATE_PATH),
            log_dir: env_path("ADOS_PLUGIN_LOG_DIR", PLUGIN_LOG_DIR),
            control_dir: env_path(
                "ADOS_PLUGIN_HOST_DIR",
                crate::control::default_control_dir(),
            ),
            loopback_guard_state: ados_protocol::paths::plugin_loopback_guard_json(),
            socket_dir: env_path(
                "ADOS_PLUGIN_SOCKET_DIR",
                crate::server::default_socket_dir(),
            ),
            token_secret: env_path(
                "ADOS_PLUGIN_TOKEN_SECRET",
                crate::token_secret::PLUGIN_TOKEN_SECRET_PATH,
            ),
            runner: env_path("ADOS_PLUGIN_RUNNER", PLUGIN_RUNNER_BINARY),
            data_root: env_path("ADOS_PLUGIN_DATA_DIR_ROOT", PLUGIN_DATA_DIR),
            device_id_file: ados_protocol::identity::device_id_path(),
            clock_feed: ados_time::plugin_feed(&ados_config::simulation::read_gate(
                &ados_protocol::paths::config_path(),
            ))
            .map(|_| ados_time::relay_socket(&run_dir)),
            run_dir,
        }
    }
}
