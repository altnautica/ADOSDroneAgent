//! Decides whether the hotspot runs, and keeps it running.
//!
//! The hotspot is wanted while the operator's switch is on
//! (`network.hotspot.enabled`, mirrored by the `hotspot-enabled` marker). One
//! radio cannot be an access point and a client of another network at the same
//! time, so an adapter that carries the node's own Wi-Fi connection is not taken
//! for it, not even while that connection is down for a moment. On a node whose
//! only Wi-Fi radio is that one, the hotspot stands down until the connection has
//! been gone for minutes: it is a first-boot lifeline, and redundant once the
//! node is reachable over the network it joined.
//!
//! A pass runs every [`HOTSPOT_INTERVAL`] and at once when the config changes.
//! It is level-triggered and has no give-up: a radio that failed to start, an
//! adapter that enumerated late and one that was unplugged and came back are all
//! the same case. Each pass publishes what it found as the `ap-guard` sidecar.
//!
//! The automatic radios keep clear of the long-range radio's channels. A change
//! of those restarts them, so it waits while a drone may be armed, and the
//! sidecar says so.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ados_protocol::armed::ArmedProbe;
use ados_protocol::paths::FLEET_MEMBERS_JSON;
use ados_protocol::radio_groups::RadioGroupsDoc;
use ados_protocol::sidecar::read_fresh_from;
use tokio::sync::Mutex;
use tracing::{info, warn};

use crate::managers::hostapd::{HostapdManager, HotspotConfig, HotspotStatus};

/// How often the hotspot is checked. An unplugged adapter's drones are waiting
/// for it, so this is far below the uplink router's own cadence.
pub const HOTSPOT_INTERVAL: Duration = Duration::from_secs(3);

/// How long a change an operator asked for gets to come on the air before the
/// answer says it did not, and how often it is looked at meanwhile.
const START_BUDGET: Duration = Duration::from_secs(12);
const START_POLL: Duration = Duration::from_millis(500);

/// How long a lone radio group must stay on its channel before the hotspot makes
/// room for it.
const ONE_GROUP_SETTLES: Duration = Duration::from_secs(60);

/// The operator's switch (`network.hotspot.enabled`), mirrored by the installer
/// and by every config write.
const HOTSPOT_ENABLED_FLAG: &str = "/etc/ados/hotspot-enabled";

/// Reason strings surfaced on the guard sidecar / status for diagnosability.
pub const REASON_STANDDOWN: &str = "single_radio_client_uplink";
pub const REASON_NOT_SINGLE_RADIO: &str = "not_single_radio";
pub const REASON_NO_CLIENT_UPLINK: &str = "no_client_uplink";

/// Whether the hotspot stands down, and why: only on a node with exactly one
/// Wi-Fi radio, the flight radio not counted, that is carrying a client uplink.
pub fn decide(wifi_phy_count: usize, client_uplink_active: bool) -> (bool, &'static str) {
    match (wifi_phy_count, client_uplink_active) {
        (1, true) => (true, REASON_STANDDOWN),
        (1, false) => (false, REASON_NO_CLIENT_UPLINK),
        _ => (false, REASON_NOT_SINGLE_RADIO),
    }
}

/// The files the guard reads and writes.
#[derive(Debug, Clone)]
pub struct GuardPaths {
    pub config: PathBuf,
    /// The operator's switch.
    pub enabled: PathBuf,
    /// Names the interface a client join has taken; see
    /// [`crate::paths::ap_was_enabled_flag`].
    pub claimed: PathBuf,
    pub sidecar: PathBuf,
    /// Holds the radio groups and the fleet document.
    pub run_dir: PathBuf,
}

impl Default for GuardPaths {
    fn default() -> Self {
        Self {
            config: ados_protocol::paths::config_path(),
            enabled: PathBuf::from(HOTSPOT_ENABLED_FLAG),
            claimed: crate::paths::ap_was_enabled_flag(),
            sidecar: ados_protocol::paths::ap_guard_json(),
            run_dir: ados_protocol::paths::run_dir(),
        }
    }
}

/// The hotspot and the config file version it was last configured from.
struct Hotspot {
    manager: HostapdManager,
    config_seen: Option<Option<SystemTime>>,
    /// The channel of the one radio group that runs, and since when.
    one_group: Option<(u8, Instant)>,
}

/// The one owner of the hotspot, shared by its loop and the command socket.
#[derive(Clone)]
pub struct SetupApGuard {
    hotspot: Arc<Mutex<Hotspot>>,
    paths: Arc<GuardPaths>,
    armed: Arc<dyn ArmedProbe>,
    start_budget: Duration,
    one_group_settles: Duration,
}

impl SetupApGuard {
    /// Guard over `manager` with the canonical paths. `armed` answers for the
    /// drones of this ground station.
    pub fn new(manager: HostapdManager, armed: Arc<dyn ArmedProbe>) -> Self {
        Self::with_paths(manager, armed, GuardPaths::default())
    }

    /// Full constructor (tests).
    pub fn with_paths(
        manager: HostapdManager,
        armed: Arc<dyn ArmedProbe>,
        paths: GuardPaths,
    ) -> Self {
        Self {
            hotspot: Arc::new(Mutex::new(Hotspot {
                manager,
                config_seen: None,
                one_group: None,
            })),
            paths: Arc::new(paths),
            armed,
            start_budget: START_BUDGET,
            one_group_settles: ONE_GROUP_SETTLES,
        }
    }

    /// Wait this long in [`Self::apply`] instead (tests).
    #[cfg(test)]
    fn with_start_budget(mut self, budget: Duration) -> Self {
        self.start_budget = budget;
        self
    }

    /// Drop a claim left by a join this process was not there for: the daemon
    /// that held the radio for it is gone. A client that is still connected is
    /// seen on the radio itself.
    pub fn forget_stale_claim(&self) {
        let _ = std::fs::remove_file(&self.paths.claimed);
    }

    /// Whether the operator wants the hotspot.
    fn wanted(&self) -> bool {
        self.paths.enabled.exists()
    }

    /// One pass.
    pub async fn tick(&self) {
        let mut hotspot = self.hotspot.lock().await;
        self.pass(&mut hotspot).await;
    }

    async fn pass(&self, hotspot: &mut Hotspot) -> HotspotStatus {
        self.reload(hotspot);
        self.follow_groups(hotspot);
        let on = self.wanted();
        let claimed = std::fs::read_to_string(&self.paths.claimed).ok();
        let armed = self.drone_armed();
        let manager = &mut hotspot.manager;
        manager
            .tick(
                on,
                claimed.as_deref().map(str::trim).filter(|c| !c.is_empty()),
                armed,
            )
            .await;
        let wifi_phy_count = manager.wifi_phy_count();
        let client_uplink_active = manager.client_uplink_active();
        let (standing_down, reason) = decide(wifi_phy_count, client_uplink_active);
        let status = HotspotStatus {
            ssid: manager.ssid(),
            radios: manager.radios(on),
            standing_down,
            reason: reason.to_string(),
            wifi_phy_count,
            client_uplink_active,
            pending: manager.pending(),
            warnings: manager.warnings(),
            updated_ms: now_ms(),
        };
        if let Err(e) =
            ados_protocol::sidecar::write_json_atomic(&self.paths.sidecar, &status, 0o644)
        {
            warn!(error = %e, "ap_guard_sidecar_write_failed");
        }
        status
    }

    /// Tell the hotspot which channels the long-range radio runs on. A missing or
    /// old document says nothing. One group counts once it has stayed on its
    /// channel for a while: a receive plane that restarts brings its groups back
    /// one at a time, and a lone one may hop.
    fn follow_groups(&self, hotspot: &mut Hotspot) {
        let doc = RadioGroupsDoc::read_fresh(&self.paths.run_dir, SystemTime::now());
        let Some(doc) = doc.filter(|d| !d.groups.is_empty()) else {
            hotspot.one_group = None;
            return;
        };
        if doc.several() {
            hotspot.one_group = None;
        } else {
            let channel = doc.groups[0].channel;
            let since = match hotspot.one_group {
                Some((on, since)) if on == channel => since,
                _ => Instant::now(),
            };
            hotspot.one_group = Some((channel, since));
            if since.elapsed() < self.one_group_settles {
                return;
            }
        }
        let channels = doc.groups.iter().map(|g| g.channel.into()).collect();
        hotspot.manager.set_radio_groups(channels);
    }

    /// Whether a drone may be flying on this ground station: by the relayed
    /// MAVLink, or by its own word in the fleet document.
    fn drone_armed(&self) -> bool {
        if self.armed.treated_as_armed() {
            return true;
        }
        let path = self.paths.run_dir.join(FLEET_MEMBERS_JSON);
        read_fresh_from::<serde_json::Value>(&path, "fleet-members", SystemTime::now())
            .fresh()
            .as_ref()
            .and_then(|doc| doc.get("members")?.as_array())
            .is_some_and(|all| all.iter().any(|m| m["armed"] == true))
    }

    /// Read the config when the file changed. One that does not parse leaves the
    /// hotspot on what it runs: a typo must not take the network down.
    fn reload(&self, hotspot: &mut Hotspot) {
        let modified = std::fs::metadata(&self.paths.config)
            .and_then(|m| m.modified())
            .ok();
        if hotspot.config_seen == Some(modified) {
            return;
        }
        hotspot.config_seen = Some(modified);
        match HotspotConfig::load(&self.paths.config) {
            Ok(config) => hotspot.manager.configure(config),
            Err(e) => warn!(error = %e, "hotspot_config_invalid_keeping_the_last_one"),
        }
    }

    /// Apply the saved settings now, with a new passphrase if one is given, and
    /// wait for the result. `Err` carries `E_AP_INVALID_CONFIG`,
    /// `E_AP_APPLY_FAILED` or `E_AP_START_FAILED`; after the last one the loop
    /// keeps trying.
    pub async fn apply(&self, passphrase: Option<&str>) -> Result<(), String> {
        let mut hotspot = self.hotspot.lock().await;
        if let Some(value) = passphrase {
            crate::managers::validate_ap_settings(None, Some(value), None)
                .map_err(|e| format!("E_AP_INVALID_CONFIG: {e}"))?;
            hotspot
                .manager
                .set_passphrase(value)
                .map_err(|e| format!("E_AP_APPLY_FAILED: {e}"))?;
        }
        let deadline = Instant::now() + self.start_budget;
        loop {
            let status = self.pass(&mut hotspot).await;
            let settled = !self.wanted()
                || status.standing_down
                || hotspot.manager.keeps_own_wifi()
                || (hotspot.manager.any_up() && hotspot.manager.all_up());
            if settled {
                info!(ssid = %status.ssid, radios = status.radios.len(), "ap_config_applied");
                return Ok(());
            }
            if Instant::now() >= deadline {
                return if hotspot.manager.any_up() {
                    Ok(())
                } else {
                    Err("E_AP_START_FAILED".to_string())
                };
            }
            tokio::time::sleep(START_POLL).await;
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "ap_guard_tests.rs"]
mod tests;
