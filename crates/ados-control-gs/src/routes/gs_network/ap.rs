//! The AP leg of the aggregate network view: the hotspot's radios, who is on
//! them, and why the hotspot is up or down.

use ados_config::hotspot::HotspotRadio;
use ados_net::managers::{HotspotStatus, RadioStatus, AP_ADDR};

use super::*;

/// The AP leg.
///
/// The network daemon owns the hotspot and publishes what each radio is doing
/// (the `ap-guard` sidecar in `run_dir`), so this reports its answer and never
/// one of its own. The clients of a radio on the air are read here, off the
/// radio itself.
pub(crate) async fn ap_view(cfg: &Value, run_dir: &Path) -> ApView {
    let sidecar = run_dir.join(ados_protocol::paths::AP_GUARD_JSON);
    let live =
        ados_control_core::probe::offload(move || ados_net::managers::read_hotspot_from(&sidecar))
            .await
            .flatten();
    let hotspot: HotspotSection = cfg
        .pointer(HOTSPOT_POINTER)
        .and_then(|h| serde_json::from_value(h.clone()).ok())
        .unwrap_or_default();
    let configured_id = cfg.pointer("/agent/device_id").and_then(Value::as_str);
    let mut view = ap_view_compose(&hotspot, live, || {
        ados_protocol::identity::device_id(configured_id)
    });
    for radio in &mut view.radios {
        if let (true, Some(iface)) = (radio.up, &radio.iface) {
            radio.clients = station_macs(iface).await;
        }
    }
    view.connected_clients = view
        .radios
        .iter()
        .flat_map(|r| r.clients.iter().flatten().cloned())
        .collect();
    view
}

/// The AP leg of the aggregate network view.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ApView {
    /// Whether any Wi-Fi radio is joined to a network as a client; `null` while
    /// the network service does not answer.
    pub client_uplink_active: Option<bool>,
    /// Every client on any radio, by MAC address.
    pub connected_clients: Vec<String>,
    /// The saved on/off switch; `null` beside `configError`.
    pub enabled: Option<bool>,
    /// The ground station's address on its hotspot while a radio is on the air,
    /// else `null`.
    pub gateway: Option<&'static str>,
    /// A change of channel that waits until no drone is armed, in words for the
    /// operator.
    pub pending: Option<String>,
    pub radios: Vec<ApRadio>,
    /// Whether at least one radio says it is on the air; `null` when the network
    /// service does not answer.
    pub running: Option<bool>,
    /// The name every radio broadcasts, or will once the hotspot is on.
    pub ssid: Option<String>,
    /// `unknown` while the network service does not answer.
    pub standdown_reason: String,
    /// The hotspot is down because the node's only Wi-Fi radio is joined to a
    /// network.
    pub standing_down: bool,
    /// What the operator should know about the channels in use.
    pub warnings: Vec<String>,
    /// Wi-Fi radios on the node, the long-range one not counted; `null` while
    /// the network service does not answer.
    pub wifi_phy_count: Option<usize>,
}

/// One radio of the hotspot. `id`, `match` and the four settings are the ones a
/// `PUT .../network/ap` takes, so a client can send a row back changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ApRadio {
    /// The address its clients know it by; `null` without an adapter.
    pub bssid: Option<String>,
    pub channel: u16,
    /// The clients on it, by MAC address; `null` when it is not on the air or
    /// could not be asked.
    pub clients: Option<Vec<String>>,
    /// Why it is not on the air, in words an operator can act on.
    pub error: Option<String>,
    pub id: String,
    /// The interface it runs on; `null` without an adapter.
    pub iface: Option<String>,
    /// The adapter it is tied to, by MAC address or USB port; empty is
    /// automatic.
    #[serde(rename = "match")]
    pub selector: String,
    pub max_stations: u32,
    /// `n`, `ac` or `ax`.
    pub standard: String,
    pub up: bool,
    pub width_mhz: u16,
}

impl From<RadioStatus> for ApRadio {
    fn from(radio: RadioStatus) -> Self {
        Self {
            bssid: radio.bssid,
            channel: radio.channel,
            clients: None,
            error: radio.error,
            id: radio.id,
            iface: radio.iface,
            selector: radio.selector,
            max_stations: radio.max_stations,
            standard: radio.standard,
            up: radio.up,
            width_mhz: radio.width_mhz,
        }
    }
}

/// A saved radio nobody has reported on.
fn unreported(radio: &HotspotRadio, enabled: bool) -> ApRadio {
    ApRadio {
        bssid: None,
        channel: radio.channel,
        clients: None,
        error: enabled.then(|| "The network service is not running".to_string()),
        id: radio.id.clone(),
        iface: None,
        selector: radio.selector.clone(),
        max_stations: radio.max_stations,
        standard: radio.standard.as_str().to_string(),
        up: false,
        width_mhz: radio.width_mhz,
    }
}

/// Compose the view from the saved settings and what the hotspot's owner last
/// published (`None` while it is not running). The clients are filled in after.
pub(super) fn ap_view_compose(
    saved: &HotspotSection,
    live: Option<HotspotStatus>,
    device_id: impl FnOnce() -> String,
) -> ApView {
    let base = ApView {
        client_uplink_active: None,
        connected_clients: Vec::new(),
        enabled: Some(saved.enabled),
        gateway: None,
        pending: None,
        radios: Vec::new(),
        running: None,
        ssid: None,
        standdown_reason: "unknown".to_string(),
        standing_down: false,
        warnings: Vec::new(),
        wifi_phy_count: None,
    };
    match live {
        Some(live) => {
            let running = live.radios.iter().any(|r| r.up);
            ApView {
                client_uplink_active: Some(live.client_uplink_active),
                gateway: running.then_some(AP_ADDR),
                pending: live.pending,
                radios: live.radios.into_iter().map(ApRadio::from).collect(),
                running: Some(running),
                ssid: Some(live.ssid),
                standdown_reason: live.reason,
                standing_down: live.standing_down,
                warnings: live.warnings,
                wifi_phy_count: Some(live.wifi_phy_count),
                ..base
            }
        }
        None => ApView {
            radios: saved
                .radios
                .iter()
                .map(|r| unreported(r, saved.enabled))
                .collect(),
            ssid: Some(ados_net::managers::resolve_ssid(&saved.ssid, &device_id())),
            ..base
        },
    }
}

/// The clients of `iface`, or `None` when the radio could not be asked.
async fn station_macs(iface: &str) -> Option<Vec<String>> {
    let out = ados_control_core::probe::capture(
        "iw",
        &["dev", iface, "station", "dump"],
        ados_control_core::probe::PROBE_TIMEOUT,
    )
    .await;
    match out {
        ados_control_core::probe::ProbeOutput::Ok(text) => Some(parse_station_dump(&text)),
        ados_control_core::probe::ProbeOutput::Unavailable => None,
    }
}

/// Parse the MAC addresses out of `iw … station dump` output: each associated
/// station begins with a `Station <mac> …` line whose second whitespace token is
/// the MAC, lowercased.
pub(super) fn parse_station_dump(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("Station "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(str::to_lowercase)
        .collect()
}
