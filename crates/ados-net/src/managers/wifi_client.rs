//! WiFi client (station) manager.
//!
//! A radio either serves the hotspot or joins a network, never both. A join
//! prefers a radio the hotspot does not use; when it has to take one that it
//! does, it names the interface in a flag file, stops that radio's hostapd and
//! hands the interface to NetworkManager. Removing the flag gives the radio
//! back: the hotspot's own loop starts serving on it again within seconds.
//! NetworkManager owns credential storage; we persist only the "enabled on
//! boot" flag and the last SSID. Implements the [`UplinkManager`] trait.
//!
//! The interface is resolved by what the radio is
//! ([`ados_protocol::netif::station_interface`]) on every call, never assumed
//! to be `wlan0`: names race at boot, an onboard chip can register after this process
//! starts, and a station bound to the wrong name runs `nmcli` on the aircraft's
//! flight radio. The lock file is named after the resolved interface for the
//! same reason.
//!
//! RISK: the station lock must live across the whole `stop-hostapd → nmcli
//! connect` window and be released only by [`WifiClientManager::leave`] (or a
//! failed join's cleanup). It is held in the manager struct, not taken and
//! dropped per call.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use tracing::warn;

use crate::cmd::CmdRunner;
use crate::managers::hostapd;
use crate::router::UplinkManager;

use self::lock::Wlan0Lock;

pub mod fleet;
mod join;
mod profiles;
pub use profiles::forget_all_networks;

const CLIENT_CONFIG_PATH: &str = "/etc/ados/ground-station-wifi-client.json";

const RUN_TIMEOUT: Duration = Duration::from_secs(15);
const SHORT_TIMEOUT: Duration = Duration::from_secs(5);
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(10);

/// Persisted client config. Field order matches the Python dict insertion
/// order so `to_string_pretty` byte-matches `json.dumps(indent=2)`.
#[derive(Debug, Clone, Default, Serialize, serde::Deserialize)]
pub struct ClientConfig {
    #[serde(default)]
    pub enabled_on_boot: bool,
    #[serde(default)]
    pub last_ssid: Option<String>,
}

/// The advisory lock file name for a station interface.
///
/// Derived from the interface rather than fixed at `ados-wlan0.lock`: the lock
/// only keeps hostapd off the radio while both holders name the same file, so a
/// lock named for `wlan0` held while the station drives `wlan1` excludes nobody.
fn lock_file_name(iface: &str) -> String {
    format!("ados-{iface}.lock")
}

/// [`lock_file_name`] under `dir` (the run directory: the daemon's sandbox
/// leaves the system lock directory read-only).
fn lock_path_for(dir: &Path, iface: &str) -> PathBuf {
    dir.join(lock_file_name(iface))
}

/// Names the station interface, or `None` when the node has none right now.
type StationResolver = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// Names the hostapd unit configured on an interface, or `None` when the
/// hotspot does not use it.
type HostingUnit = fn(&str) -> Option<String>;

/// NetworkManager-backed WiFi station manager.
pub struct WifiClientManager {
    /// Asked on every call: an onboard radio can register well after this
    /// process starts, and a name can move to another radio while it runs.
    station: StationResolver,
    hosting: HostingUnit,
    runner: Arc<dyn CmdRunner>,
    /// Holds the lock files and the radio's sidecar.
    run_dir: PathBuf,
    /// Names the interface a join has taken; the hotspot leaves it alone while
    /// the file exists.
    claim_path: PathBuf,
    client_config_path: PathBuf,
    /// The held station advisory lock and its file. `Some` while we own the
    /// radio for STA mode across the stop-hostapd → connect window; dropped on
    /// `leave`.
    lock: Option<(PathBuf, Wlan0Lock)>,
}

impl WifiClientManager {
    /// Manager with canonical paths and the production runner.
    pub fn new(runner: Arc<dyn CmdRunner>) -> Self {
        Self::with_station(
            Box::new(ados_protocol::netif::station_interface),
            hostapd::hosting_unit,
            runner,
            ados_protocol::paths::run_dir(),
            crate::paths::ap_was_enabled_flag(),
            PathBuf::from(CLIENT_CONFIG_PATH),
        )
    }

    /// Manager pinned to `interface`, which the hotspot does not use, with
    /// `run_dir` standing in for the run directory (tests).
    pub fn with_paths(
        interface: impl Into<String>,
        runner: Arc<dyn CmdRunner>,
        run_dir: PathBuf,
        claim_path: PathBuf,
        client_config_path: PathBuf,
    ) -> Self {
        let interface = interface.into();
        Self::with_station(
            Box::new(move || Some(interface.clone())),
            |_| None,
            runner,
            run_dir,
            claim_path,
            client_config_path,
        )
    }

    fn with_station(
        station: StationResolver,
        hosting: HostingUnit,
        runner: Arc<dyn CmdRunner>,
        run_dir: PathBuf,
        claim_path: PathBuf,
        client_config_path: PathBuf,
    ) -> Self {
        Self {
            station,
            hosting,
            runner,
            run_dir,
            claim_path,
            client_config_path,
            lock: None,
        }
    }

    /// The station interface as it resolves now.
    fn interface(&self) -> Option<String> {
        (self.station)()
    }

    /// The interface the flight radio reports it took, if any.
    fn radio_interface(&self) -> Option<String> {
        ados_protocol::netif::radio_interface_from(
            &self.run_dir.join(ados_protocol::paths::WFB_STATS_JSON),
        )
    }

    /// True while the manager holds the station advisory lock.
    pub fn holds_lock(&self) -> bool {
        self.lock.is_some()
    }

    // ---------------- lock handling ----------------

    /// Acquire the exclusive non-blocking lock of station interface `iface` and
    /// stash it in the struct. Returns false when another holder owns it.
    fn acquire_lock(&mut self, iface: &str) -> bool {
        let path = lock_path_for(&self.run_dir, iface);
        if self.lock.as_ref().is_some_and(|(held, _)| *held == path) {
            return true;
        }
        match Wlan0Lock::try_acquire(&path) {
            Ok(lk) => {
                self.lock = Some((path, lk));
                true
            }
            Err(exc) => {
                warn!(path = %path.display(), error = %exc, "station_lock_failed");
                false
            }
        }
    }

    /// Drop the held lock (LOCK_UN + close happen in `Wlan0Lock::drop`).
    fn release_lock(&mut self) {
        self.lock = None;
    }

    /// Whether the hotspot is being served on `iface` right now.
    async fn is_hosting(&self, iface: &str) -> bool {
        let Some(unit) = (self.hosting)(iface) else {
            return false;
        };
        let out = self
            .runner
            .run(&["systemctl", "is-active", &unit], SHORT_TIMEOUT)
            .await;
        out.stdout.trim() == "active"
    }

    /// Mark `iface` as taken by a join.
    fn claim_radio(&self, iface: &str) {
        if let Some(parent) = self.claim_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(exc) = std::fs::write(&self.claim_path, format!("{iface}\n")) {
            warn!(error = %exc, "station_claim_write_failed");
        }
    }

    /// Give the radio back to the hotspot, if it uses one.
    fn unclaim_radio(&self) {
        match std::fs::remove_file(&self.claim_path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(exc) => warn!(error = %exc, "station_claim_clear_failed"),
        }
    }

    // ---------------- client config ----------------

    fn load_client_config(&self) -> ClientConfig {
        ados_protocol::sidecar::read_fresh_from(
            &self.client_config_path,
            "ground-station-wifi-client",
            std::time::SystemTime::now(),
        )
        .fresh()
        .unwrap_or_default()
    }

    /// Persist `{enabled_on_boot, last_ssid}` as `json.dumps(indent=2)+"\n"`,
    /// atomically.
    fn save_client_config(&self, data: &ClientConfig) {
        let body = match serde_json::to_string_pretty(data) {
            Ok(s) => format!("{s}\n"),
            Err(exc) => {
                warn!(error = %exc, "client_config_encode_failed");
                return;
            }
        };
        if let Err(exc) =
            ados_protocol::sidecar::write_durable(&self.client_config_path, body.as_bytes())
        {
            warn!(error = %exc, "client_config_write_failed");
        }
    }

    /// Set the "rejoin on boot" flag, preserving the last SSID.
    pub async fn set_enabled_on_boot(&self, enabled: bool) -> ClientConfig {
        let mut data = self.load_client_config();
        data.enabled_on_boot = enabled;
        self.save_client_config(&data);
        data
    }

    // ---------------- public API ----------------
}

#[async_trait]
impl UplinkManager for WifiClientManager {
    async fn is_up(&self) -> bool {
        self.status()
            .await
            .get("connected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }
    fn get_iface(&self) -> String {
        self.interface().unwrap_or_default()
    }
    async fn get_gateway(&self) -> Option<String> {
        self.status()
            .await
            .get("gateway")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }
}

fn err_or(stderr: &str, fallback: &str) -> String {
    let t = stderr.trim();
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

/// The advisory wlan0 lock. On Linux it is a real `flock(LOCK_EX|LOCK_NB)` held
/// on an open fd via `nix::fcntl::Flock`; the lock is released (`LOCK_UN`) and
/// the fd closed when the value is dropped. On non-Linux dev hosts an
/// equivalent `flock` is taken through a tiny libc FFI so the lock-lifetime
/// behavior is the same and testable.
mod lock;

#[cfg(test)]
mod tests;
