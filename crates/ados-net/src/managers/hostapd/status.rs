//! What the hotspot publishes about itself.

use serde::{Deserialize, Serialize};

use super::*;

/// How old the published state may be and still describe the hotspot. It is
/// rewritten every few seconds, so an older one was left by a daemon that is
/// not running.
const MAX_AGE: Duration = Duration::from_secs(15);

/// One radio, as asked for and as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RadioStatus {
    pub id: String,
    /// The adapter the config names; empty is automatic.
    #[serde(rename = "match")]
    pub selector: String,
    /// The interface it serves on; `None` without an adapter.
    pub iface: Option<String>,
    /// The address its clients know it by.
    pub bssid: Option<String>,
    /// While it is up these four are what it runs, narrowed to what the adapter
    /// allows; before that, what it is going to run.
    pub channel: u16,
    pub width_mhz: u16,
    pub standard: String,
    pub max_stations: u32,
    /// Whether the radio itself says it is broadcasting.
    pub up: bool,
    /// Why it is not, in words an operator can act on.
    pub error: Option<String>,
}

/// The hotspot's state, the `ap-guard` sidecar's body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotspotStatus {
    /// The name every radio broadcasts.
    pub ssid: String,
    pub radios: Vec<RadioStatus>,
    /// The hotspot is down because the node's only Wi-Fi radio is joined to a
    /// network.
    pub standing_down: bool,
    pub reason: String,
    /// Wi-Fi radios on the node, the flight radio not counted.
    pub wifi_phy_count: usize,
    pub client_uplink_active: bool,
    /// A change of channel that waits until no drone is armed.
    #[serde(default)]
    pub pending: Option<String>,
    /// What an operator should know about the channels in use.
    #[serde(default)]
    pub warnings: Vec<String>,
    pub updated_ms: u64,
}

/// The hotspot's state as the network daemon last published it; `None` when the
/// daemon is not running, on a node without one included.
pub fn read_hotspot() -> Option<HotspotStatus> {
    read_hotspot_from(&ados_protocol::paths::ap_guard_json())
}

/// [`read_hotspot`] from an explicit path.
pub fn read_hotspot_from(path: &std::path::Path) -> Option<HotspotStatus> {
    let now = std::time::SystemTime::now();
    ados_protocol::sidecar::file_age(path, now).filter(|age| *age <= MAX_AGE)?;
    ados_protocol::sidecar::read_fresh_from(path, "ap-guard", now).last_written()
}

impl HostapdManager {
    /// Every radio of the last pass. `on` is false while the hotspot is switched
    /// off, when a radio that could serve has nothing wrong with it.
    pub fn radios(&self, on: bool) -> Vec<RadioStatus> {
        self.rows
            .iter()
            .map(|row| {
                let live = self.live.get(&row.want.id).filter(|_| on);
                let base = RadioStatus {
                    id: row.want.id.clone(),
                    selector: row.want.selector.clone(),
                    iface: None,
                    bssid: None,
                    channel: row.want.channel,
                    width_mhz: row.want.width_mhz,
                    standard: row.want.standard.as_str().to_string(),
                    max_stations: row.want.max_stations,
                    up: false,
                    error: None,
                };
                match &row.serve {
                    Ok(serving) => RadioStatus {
                        iface: Some(serving.iface.clone()),
                        bssid: serving.mac.clone(),
                        channel: live.and_then(|l| l.channel).unwrap_or(serving.channel),
                        width_mhz: serving.width_mhz,
                        standard: serving.standard.as_str().to_string(),
                        up: live.is_some_and(|l| l.up),
                        error: live.and_then(|l| l.error.clone()),
                        ..base
                    },
                    Err(why) => RadioStatus {
                        error: Some(why.to_string()),
                        ..base
                    },
                }
            })
            .collect()
    }
}
