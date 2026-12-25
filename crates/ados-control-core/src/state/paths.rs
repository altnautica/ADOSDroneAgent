//! The filesystem paths the shared state carries: the pairing routes' files and
//! the node's resolved roots.

use std::path::PathBuf;

/// The on-disk paths the pairing routes read and write. Cloned per connection
/// (it is small + cheap). The pairing-info route reads the config, the pairing
/// document, the radio key dir, and the bind-state sidecar live on each request,
/// so the paths —
/// not pre-read snapshots — live in the state. Each is injectable so a test
/// redirects them at a tempdir.
#[derive(Clone, Debug)]
pub struct PairingPaths {
    /// The agent config (`/etc/ados/config.yaml`) the pairing-info route projects
    /// for device identity, profile, and the radio peer.
    pub config: PathBuf,
    /// The pairing-state document the info route reads and the claim/unpair
    /// handlers write.
    pub pairing_json: PathBuf,
    /// The WFB key directory (`/etc/ados/wfb`); the presence of `tx.key`/`rx.key`
    /// is the `radio_paired` signal.
    pub wfb_key_dir: PathBuf,
    /// The WFB bind-session sentinel (`/run/ados/bind-state.json`) the info route
    /// folds into `bind_state`.
    pub bind_state: PathBuf,
    /// The profile-source sentinel (`/etc/ados/profile.conf`) the profile resolver
    /// falls back to when `agent.profile` is `auto`/empty. Threaded so the resolve
    /// is path-injectable (a test points it at a tempdir).
    pub profile_conf: PathBuf,
    /// The ground-station role sentinel (`/etc/ados/mesh/role`) the profile resolver
    /// reads for a ground station. Threaded so the resolve is path-injectable.
    pub mesh_role: PathBuf,
    /// The per-pair relay peer secret (`/etc/ados/secrets/relay-peer-secret`)
    /// unpair removes, the relay-secret route accepts, and full status reports
    /// the presence of. Threaded so a test points it at a tempdir.
    pub relay_secret: PathBuf,
}

/// The node's filesystem roots, resolved once (from `ADOS_CONFIG`,
/// `ADOS_RUN_DIR`, `ADOS_ETC_DIR` and `ADOS_VAR_DIR`) at daemon
/// startup. Route handlers read these instead of the environment, so a test
/// points every route at a tempdir through the state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodePaths {
    /// The agent config file (default `/etc/ados/config.yaml`).
    pub config: PathBuf,
    /// The runtime directory live sidecars and sockets sit under (default
    /// `/run/ados`).
    pub run_dir: PathBuf,
    /// The persistent config directory (default `/etc/ados`).
    pub etc_dir: PathBuf,
    /// Where the agent keeps its own state (default `/var/ados`).
    pub var_dir: PathBuf,
}

impl NodePaths {
    /// The roots the environment names, each defaulted by `ados_protocol::paths`.
    pub fn from_env() -> Self {
        Self {
            config: ados_protocol::paths::config_path(),
            run_dir: ados_protocol::paths::run_dir(),
            etc_dir: ados_protocol::paths::etc_dir(),
            var_dir: agent_state_dir(),
        }
    }
}

/// The directory the agent keeps its own state in: `ADOS_VAR_DIR` when set, else
/// `/var/ados`, else (macOS) `var` under the per-user install. The CLI reads the
/// files here from the same place.
pub fn agent_state_dir() -> PathBuf {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(dir) = set("ADOS_VAR_DIR") {
        return PathBuf::from(dir);
    }
    if !cfg!(target_os = "macos") {
        return PathBuf::from("/var/ados");
    }
    let home = set("ADOS_HOME").map(PathBuf::from);
    home.or_else(|| set("HOME").map(|h| PathBuf::from(h).join(".ados")))
        .unwrap_or_else(std::env::temp_dir)
        .join("var")
}
