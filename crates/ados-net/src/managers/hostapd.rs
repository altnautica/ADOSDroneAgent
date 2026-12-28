//! The ground station's own Wi-Fi network, on as many radios as it has.
//!
//! One hostapd process per radio (`ados-hostapd@<id>.service`), all under one
//! name and one passphrase, so a client that is turned away by a full radio, or
//! loses the one it is on, joins another by itself. Every radio is a port of one
//! bridge that carries `192.168.4.1/24` and one DHCP server, so the address the
//! clients talk to never depends on which radios are alive.
//!
//! [`HostapdManager::tick`] is level-triggered: each pass looks at the adapters
//! that are plugged in, plans which of them serve ([`plan`]) and brings only the
//! radios that differ in line. A dead or unplugged adapter therefore never
//! touches the others, and one that comes back is served again on the next pass.
//!
//! The units exec `/usr/sbin/hostapd` themselves, so "is the unit active?" only
//! says a process is alive; it does not prove an SSID is being broadcast. The
//! radio itself is asked (`iw dev <iface> info`: interface type plus whether the
//! phy holds an operating channel, which it only does once the BSS is
//! beaconing), and a transmit delta counter corroborates it. See [`ApLiveness`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_config::hotspot::HotspotSettings;
use ados_protocol::netif::{self, WirelessIface};
use tracing::{error, info, warn};

use crate::cmd::CmdRunner;

mod channel;
mod coexist;
mod handoff;
mod health;
mod inventory;
mod network;
mod own_wifi;
mod passphrase;
mod plan;
mod reconcile;
mod render;
mod settings;
mod status;

pub use handoff::{hosting_unit, release_radio};
pub use health::{parse_iw_info, ApLiveness, RadioView};
pub use settings::{
    build_ssid, honoured_ssid, resolve_ssid, short_id, validate_ap_settings, AP_SSID_PREFIX,
};
pub use status::{read_hotspot, read_hotspot_from, HotspotStatus, RadioStatus};

/// The ground station's address on its own network.
pub const AP_ADDR: &str = "192.168.4.1";
const AP_CIDR: &str = "192.168.4.1/24";
const DNSMASQ_UNIT: &str = "ados-dnsmasq-gs.service";

const CMD_TIMEOUT: Duration = Duration::from_secs(10);
const SHORT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long an adapter the hotspot did not hold before is left alone after this
/// process starts. On a cold boot NetworkManager is still joining its saved
/// networks; taking the radio first would cut the owner's own Wi-Fi.
const CLIENT_GRACE: Duration = Duration::from_secs(15);

/// What the hotspot runs on, as the config has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotspotConfig {
    pub settings: HotspotSettings,
    /// The country hostapd advertises: the operating region the long-range
    /// radio reads too, so the two halves of a node declare the same one.
    pub country: String,
    /// Whether clients get internet through this node (`share_uplink`).
    pub share_uplink: bool,
    /// The channel the long-range radio is configured for.
    pub flight_channel: u16,
}

/// The part of `video.wfb` that says where the long-range radio starts.
#[derive(serde::Deserialize)]
struct FlightChannel {
    channel: u16,
    rendezvous_channel: Option<u16>,
}

impl Default for HotspotConfig {
    fn default() -> Self {
        Self {
            settings: HotspotSettings::default(),
            country: ados_config::hotspot::DEFAULT_AP_COUNTRY.to_string(),
            share_uplink: false,
            flight_channel: 149,
        }
    }
}

impl HotspotConfig {
    /// Read it from the config file at `path`. An unusable operating region
    /// falls back, loudly, to the default country, since hostapd refuses to
    /// start on a bad code; any other error leaves the caller on what it had.
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let country = ados_config::hotspot::ap_country_from(path).unwrap_or_else(|e| {
            warn!(error = %e, "ap_country_config_invalid_using_default");
            ados_config::hotspot::DEFAULT_AP_COUNTRY.to_string()
        });
        let flight: FlightChannel = ados_config::schema::load_slice(path, "/video/wfb")?;
        Ok(Self {
            settings: ados_config::hotspot::hotspot_settings_from(path)?,
            country,
            share_uplink: ados_config::schema::load_slice(path, "/ground_station/share_uplink")?,
            flight_channel: flight.rendezvous_channel.unwrap_or(flight.channel),
        })
    }
}

/// The files and kernel trees the manager works on. Overridable so every pass
/// runs in a test directory.
#[derive(Debug, Clone)]
pub struct HotspotPaths {
    /// One `<id>.conf` per radio.
    pub hostapd_dir: PathBuf,
    pub dnsmasq_conf: PathBuf,
    pub passphrase: PathBuf,
    /// NetworkManager's drop-in directory; the hotspot leaves it alone when it
    /// does not exist.
    pub nm_conf_dir: PathBuf,
    /// `/sys/class/net`, for the transmit counters.
    pub sysfs_net: PathBuf,
}

impl Default for HotspotPaths {
    fn default() -> Self {
        Self {
            hostapd_dir: PathBuf::from(netif::HOSTAPD_CONF_DIR),
            dnsmasq_conf: PathBuf::from(crate::paths::DNSMASQ_CONF_PATH),
            passphrase: PathBuf::from(crate::paths::AP_PASSPHRASE_PATH),
            nm_conf_dir: PathBuf::from("/etc/NetworkManager/conf.d"),
            sysfs_net: PathBuf::from("/sys/class/net"),
        }
    }
}

/// The wireless adapters plugged in right now.
#[derive(Debug, Clone, Default)]
pub struct Adapters {
    pub ifaces: Vec<WirelessIface>,
    /// The one the flight radio reports it took.
    pub radio_iface: Option<String>,
    /// Whether there is a flight radio, with a network interface or without.
    pub flight_radio: bool,
}

/// Lists the adapters; a test stands in for sysfs.
pub type AdapterScan = Box<dyn Fn() -> Adapters + Send + Sync>;

fn scan_live() -> Adapters {
    let ifaces = netif::list_wireless();
    let radio_iface = netif::radio_interface();
    let flight_radio = radio_iface.is_some()
        || ifaces.iter().any(|i| i.is_flight_radio(None))
        || netif::flight_radio_plugged_in(std::path::Path::new("/sys/bus/usb/devices"));
    Adapters {
        ifaces,
        radio_iface,
        flight_radio,
    }
}

/// Runs the hotspot. One per node.
pub struct HostapdManager {
    device_id: String,
    config: HotspotConfig,
    passphrase: String,
    paths: HotspotPaths,
    runner: Arc<dyn CmdRunner>,
    scan: AdapterScan,
    adapters: Adapters,
    /// What each wiphy can do, from the last `iw phy`.
    phys: Vec<netif::phy::PhyCaps>,
    /// The plan of the last pass, one row per radio.
    rows: Vec<plan::Row>,
    /// What each radio that is meant to serve is doing, by id.
    live: BTreeMap<String, health::Live>,
    /// The adapter (MAC address) each radio id last served on. Keeps an id, and
    /// so a channel, on its adapter while another one comes or goes.
    known: BTreeMap<String, String>,
    /// Radio ids whose unit is known to be stopped.
    stopped: BTreeSet<String>,
    /// Interfaces in use as a Wi-Fi client right now.
    clients: BTreeSet<String>,
    /// The node's own Wi-Fi, which the automatic radios leave alone.
    own: own_wifi::OwnWifi,
    /// Where the automatic radios run, and where they are to; see [`coexist`].
    places: plan::Places,
    wanted_places: plan::Places,
    /// Moving there waits for the drones to be disarmed.
    change_waits: bool,
    /// The channels the long-range radio receives on, as last heard.
    group_channels: BTreeSet<u16>,
    /// Whether the bridge and the DHCP server are up; `None` before the first
    /// pass has looked.
    network_up: Option<bool>,
    /// Adapters (MAC addresses) NetworkManager was already told to leave alone
    /// when this process started: the hotspot held them before.
    held_before: BTreeSet<String>,
    client_grace: Duration,
    started: Instant,
}

impl HostapdManager {
    /// Manager on this machine's own files and adapters.
    pub fn new(device_id: &str, runner: Arc<dyn CmdRunner>) -> Self {
        Self::with_parts(
            device_id,
            runner,
            HotspotPaths::default(),
            Box::new(scan_live),
            CLIENT_GRACE,
        )
    }

    /// Full constructor (tests).
    pub fn with_parts(
        device_id: &str,
        runner: Arc<dyn CmdRunner>,
        paths: HotspotPaths,
        scan: AdapterScan,
        client_grace: Duration,
    ) -> Self {
        let places = plan::Places::saved(&paths.hostapd_dir);
        let own = own_wifi::OwnWifi::load(&paths.hostapd_dir);
        Self {
            device_id: device_id.to_string(),
            config: HotspotConfig::default(),
            passphrase: String::new(),
            known: handoff::served_adapters(&paths.hostapd_dir),
            held_before: network::nm_held(&paths.nm_conf_dir),
            paths,
            runner,
            scan,
            adapters: Adapters::default(),
            phys: Vec::new(),
            rows: Vec::new(),
            live: BTreeMap::new(),
            stopped: BTreeSet::new(),
            clients: BTreeSet::new(),
            own,
            places,
            wanted_places: places,
            change_waits: false,
            group_channels: BTreeSet::new(),
            network_up: None,
            client_grace,
            started: Instant::now(),
        }
    }

    /// Run on `config` from the next pass.
    pub fn configure(&mut self, config: HotspotConfig) {
        self.config = config;
    }

    /// The name every radio broadcasts.
    pub fn ssid(&self) -> String {
        resolve_ssid(&self.config.settings.ssid, &self.device_id)
    }

    pub fn passphrase(&self) -> &str {
        &self.passphrase
    }

    /// Whether at least one radio is on the air.
    pub fn any_up(&self) -> bool {
        self.live.values().any(|l| l.up)
    }

    /// Whether every radio the plan can serve is on the air.
    pub fn all_up(&self) -> bool {
        self.rows
            .iter()
            .filter(|r| r.serve.is_ok())
            .all(|r| self.live.get(&r.want.id).is_some_and(|l| l.up))
    }

    /// Whether any adapter is joined to a network as a client.
    pub fn client_uplink_active(&self) -> bool {
        !self.clients.is_empty()
    }

    /// How many Wi-Fi radios the node has besides the flight radio.
    pub fn wifi_phy_count(&self) -> usize {
        let radio = self.adapters.radio_iface.as_deref();
        self.adapters
            .ifaces
            .iter()
            .filter(|i| !i.is_flight_radio(radio))
            .map(|i| i.phy.as_deref().unwrap_or(&i.name))
            .collect::<BTreeSet<_>>()
            .len()
    }

    async fn systemctl(&self, action: &str, unit: &str) -> bool {
        let out = self
            .runner
            .run(&["systemctl", action, unit], CMD_TIMEOUT)
            .await;
        if !out.ok() {
            warn!(action, unit, rc = out.rc, "systemctl_nonzero");
        }
        out.ok()
    }

    async fn is_unit_active(&self, unit: &str) -> bool {
        let out = self
            .runner
            .run(&["systemctl", "is-active", unit], SHORT_TIMEOUT)
            .await;
        out.stdout.trim() == "active"
    }
}

/// Write `body` to `path` with an explicit unix mode, atomically.
fn write_with_mode(path: &std::path::Path, body: &str, mode: u32) -> std::io::Result<()> {
    ados_protocol::sidecar::write_atomic(path, body.as_bytes(), mode)
        .inspect_err(|e| error!(path = %path.display(), error = %e, "hotspot_file_write_failed"))
}

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
