//! The functions every generated `ados_protocol::paths` carries: the host
//! roots, the root resolvers and the registry lookups.

pub(super) const RUST_FNS: &str = r#"/// A per-host root directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    /// Persistent configuration (`/etc/ados`).
    Config,
    /// Sockets and sidecars (`/run/ados`).
    Run,
    /// Persistent data and stores (`/var/lib/ados`).
    Data,
    /// Log files (`/var/log/ados`).
    Logs,
    /// Installed binaries (`/opt/ados/bin`).
    Bin,
}

/// The host's default for `root`: the Linux directories on Linux and other
/// Unix hosts.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn host_root(root: Root) -> PathBuf {
    PathBuf::from(match root {
        Root::Config => ETC_DIR_DEFAULT,
        Root::Run => RUN_DIR_DEFAULT,
        Root::Data => DATA_DIR_DEFAULT,
        Root::Logs => LOG_DIR_DEFAULT,
        Root::Bin => BIN_DIR_DEFAULT,
    })
}

/// The host's default for `root`: per-user directories under
/// `~/Library` on macOS, so nothing needs elevation.
#[cfg(target_os = "macos")]
pub fn host_root(root: Root) -> PathBuf {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let support = home
        .join("Library")
        .join("Application Support")
        .join("ADOS");
    match root {
        Root::Config | Root::Data => support,
        Root::Run => support.join("run"),
        Root::Logs => home.join("Library").join("Logs").join("ADOS"),
        Root::Bin => home.join(".ados").join("bin"),
    }
}

/// The host's default for `root`: per-user directories under `%APPDATA%`
/// and `%LOCALAPPDATA%` on Windows, so nothing needs elevation.
#[cfg(windows)]
pub fn host_root(root: Root) -> PathBuf {
    let base = |var: &str| {
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    };
    let local = base("LOCALAPPDATA").join("ADOS");
    match root {
        Root::Config => base("APPDATA").join("ADOS"),
        Root::Run => local.join("run"),
        Root::Data => local,
        Root::Logs => local.join("logs"),
        Root::Bin => local.join("bin"),
    }
}

/// `env` when set and non-empty, else `fallback`.
fn env_or(env: &str, fallback: impl FnOnce() -> PathBuf) -> PathBuf {
    std::env::var_os(env)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(fallback)
}

/// The run directory: `ADOS_RUN_DIR` when set and non-empty, else the
/// host's [`Root::Run`].
pub fn run_dir() -> PathBuf {
    env_or(RUN_DIR_ENV, || host_root(Root::Run))
}

/// The registered sidecar with this id.
pub fn sidecar(id: &str) -> Option<&'static SidecarPath> {
    SIDECARS.iter().find(|s| s.id == id)
}

/// The registered socket with this id.
pub fn socket(id: &str) -> Option<&'static SocketPath> {
    SOCKETS.iter().find(|s| s.id == id)
}

/// Resolve a registry path: a `/run/ados/...` path moves under [`run_dir`], an
/// `/etc/ados/...` one under [`etc_dir`] and a `/var/lib/ados/...` one under
/// [`data_dir`]; any other absolute path is returned as registered.
pub fn resolve(path: &str) -> PathBuf {
    let under = |prefix: &str| path.strip_prefix(prefix).and_then(|r| r.strip_prefix('/'));
    if let Some(rest) = under(RUN_DIR_DEFAULT) {
        run_dir().join(rest)
    } else if let Some(rest) = under(ETC_DIR_DEFAULT) {
        etc_dir().join(rest)
    } else if let Some(rest) = under(DATA_DIR_DEFAULT) {
        data_dir().join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// The agent config file: `ADOS_CONFIG` when set and non-empty, else
/// `config.yaml` in the host's [`Root::Config`] ([`CONFIG_DEFAULT`] on Linux).
pub fn config_path() -> PathBuf {
    env_or(CONFIG_ENV, || host_root(Root::Config).join("config.yaml"))
}

/// The persistent config directory: `ADOS_ETC_DIR` when set and non-empty,
/// else the host's [`Root::Config`].
pub fn etc_dir() -> PathBuf {
    env_or(ETC_DIR_ENV, || host_root(Root::Config))
}

/// The persistent data directory: `ADOS_DATA_DIR` when set and non-empty,
/// else the host's [`Root::Data`].
pub fn data_dir() -> PathBuf {
    env_or(DATA_DIR_ENV, || host_root(Root::Data))
}

/// The log directory: `ADOS_LOG_DIR` when set and non-empty, else the host's
/// [`Root::Logs`].
pub fn log_dir() -> PathBuf {
    env_or(LOG_DIR_ENV, || host_root(Root::Logs))
}

/// The installed binaries directory: `ADOS_BIN_DIR` when set and non-empty,
/// else the host's [`Root::Bin`].
pub fn bin_dir() -> PathBuf {
    env_or(BIN_DIR_ENV, || host_root(Root::Bin))
}

/// The resolved path of a registered sidecar or socket id. An id with no
/// registry row is taken as a file name under [`run_dir`], so an unregistered
/// sentinel or journal (`uplink-active`, `mesh-events.jsonl`) resolves the same
/// way.
pub fn run_path(id: &str) -> PathBuf {
    match sidecar(id)
        .map(|s| s.path)
        .or_else(|| socket(id).map(|s| s.path))
    {
        Some(path) => resolve(path),
        None => run_dir().join(id),
    }
}

/// The freshness window of a registered sidecar, or `None` when the id is not
/// registered or the sidecar has no window.
pub fn max_age(id: &str) -> Option<Duration> {
    sidecar(id).and_then(SidecarPath::max_age)
}
"#;
