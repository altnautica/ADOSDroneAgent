//! Which profile this node's hardware suggests: drone, ground station or
//! visor.
//!
//! Each probe votes toward air or ground, and the highest score wins. A visor
//! is a rule, not a score: the sensor-hub firmware on USB, or a stock autopilot
//! board beside two or more CSI cameras with no long-range radio, makes the
//! node a visor outright, and that board's own link is then no evidence of an
//! aircraft. A tie falls to the profile already recorded, then to drone.
//!
//! The probes open ports and list buses, so they run at boot ([`seed`]) and
//! when the operator asks; every status read serves the stored result.

pub mod host;
pub mod seed;
pub mod serial;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_hal_probe::probe::cameras::{discover_csi, SystemHost};
use ados_protocol::sidecar::{read_fresh_from, write_json_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use self::host::Host;
use self::serial::FcPort;
use super::board::Board;
use super::model::{DetectSource, WizardProfile};
use super::{now_iso, Config};
use crate::routes::peripherals::{i2c_answers, usb};

/// The addresses of the front-panel OLED, and its bus.
const OLED_ADDRESSES: [u16; 2] = [0x3C, 0x3D];
const OLED_BUS: &str = "i2c-1";

/// The RTL8812 family the long-range radio uses, by product id under the
/// Realtek vendor, rebrands included.
const REALTEK: u16 = 0x0BDA;
const RADIO_PRODUCTS: [u16; 6] = [0x8812, 0x881A, 0x881B, 0x881C, 0xA81A, 0xB812];

const SENSOR_HUB: (u16, u16) = (0x1209, 0xAD05);
const STOCK_AUTOPILOT: (u16, u16) = (0x1209, 0x5741);
const MIN_VISOR_CAMERAS: usize = 2;

/// What the hostname is worth. An operator names a node once and may rewire it
/// later, so a real flight controller outweighs an old name.
const HOSTNAME_WEIGHT: i64 = 2;

/// A detection, as stored and as the setup status reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detection {
    pub profile: WizardProfile,
    pub source: DetectSource,
    #[serde(default)]
    pub ground_score: i64,
    #[serde(default)]
    pub air_score: i64,
    #[serde(default)]
    pub visor_score: i64,
    #[serde(default)]
    pub signals: BTreeMap<String, bool>,
    #[serde(default)]
    pub detected_at: Option<String>,
}

/// What a USB sensor board says about the node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hub {
    Firmware,
    /// A stock autopilot board beside enough CSI cameras for a visor.
    AutopilotWithCameras,
}

/// What the probes found.
#[derive(Debug, Clone, Default)]
struct Found {
    oled: bool,
    /// The board declares front-panel buttons. Whether any is wired cannot be
    /// read back, so it earns nothing.
    buttons: bool,
    radio: bool,
    fc_port: Option<FcPort>,
    gnss: bool,
    fc_link: bool,
    uplink: bool,
    hub: Option<Hub>,
    hostname: String,
}

/// The profile a hostname's prefix suggests, if any.
pub fn suggested_by_hostname(hostname: &str) -> Option<WizardProfile> {
    let name = hostname.trim().to_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| name.starts_with(p));
    if starts(&["groundstation", "gcs", "gs-"]) {
        Some(WizardProfile::GroundStation)
    } else if starts(&["skynode", "drone", "rig-", "uav"]) {
        Some(WizardProfile::Drone)
    } else if starts(&["visor"]) {
        Some(WizardProfile::Visor)
    } else {
        None
    }
}

/// Weigh what was found. `recorded` is the profile already in profile.conf.
fn decide(found: &Found, recorded: Option<WizardProfile>) -> Detection {
    let is_visor = match found.hub {
        Some(Hub::Firmware) => true,
        // With a long-range radio it is a stereo drone.
        Some(Hub::AutopilotWithCameras) => !found.radio,
        None => false,
    };
    let mut ground = 0;
    let mut air = 0;
    let mut visor = 0;
    if found.oled {
        ground += 3;
    }
    if found.radio {
        ground += 1;
        air += 1;
    }
    if found.uplink {
        ground += 1;
    }
    // A handheld visor carries a receiver and a display, so a fix beside an
    // OLED is no evidence of an aircraft.
    if found.gnss && !found.oled {
        air += 2;
    }
    // The visor's own sensor board is not an aircraft's flight controller.
    if !is_visor {
        air += match found.fc_port {
            Some(FcPort::Autopilot) => 6,
            Some(FcPort::Other) => 3,
            None => 0,
        };
        if found.fc_link {
            air += 3;
        }
    }
    let named = suggested_by_hostname(&found.hostname);
    match named {
        Some(WizardProfile::GroundStation) => ground += HOSTNAME_WEIGHT,
        Some(WizardProfile::Drone) => air += HOSTNAME_WEIGHT,
        Some(WizardProfile::Visor) => visor += HOSTNAME_WEIGHT,
        None => {}
    }
    if is_visor {
        visor = air.max(ground) + 1;
    }
    let score = |p: WizardProfile| match p {
        WizardProfile::Drone => air,
        WizardProfile::GroundStation => ground,
        WizardProfile::Visor => visor,
    };
    let top = air.max(ground).max(visor);
    let leaders: Vec<WizardProfile> = WizardProfile::ALL
        .into_iter()
        .filter(|p| score(*p) == top)
        .collect();
    let (profile, source) = match (leaders.as_slice(), recorded) {
        ([only], _) => (*only, DetectSource::Detected),
        (tied, Some(prior)) if tied.contains(&prior) => (prior, DetectSource::Tiebreaker),
        _ => (WizardProfile::Drone, DetectSource::Default),
    };
    let signals = [
        ("oled_i2c", found.oled),
        ("buttons_gpio", found.buttons),
        ("rtl8812", found.radio),
        ("mavlink_serial", found.fc_port.is_some()),
        ("gps_serial", found.gnss),
        ("fc_heartbeat", found.fc_link),
        ("uplink", found.uplink),
        ("sensor_hub", found.hub.is_some()),
    ];
    Detection {
        profile,
        source,
        ground_score: ground,
        air_score: air,
        visor_score: visor,
        signals: signals.map(|(k, v)| (k.to_string(), v)).into(),
        detected_at: Some(now_iso()),
    }
}

/// Whether a panel OLED answers.
pub fn oled_present(host: &Host) -> bool {
    i2c_answers(&host.dev.join(OLED_BUS), &OLED_ADDRESSES)
}

async fn probe(state: &AppState) -> Found {
    let usb = usb::discover().await;
    let has = |id: (u16, u16)| usb.iter().any(|d| (d.vid, d.pid) == id);
    let radio = usb
        .iter()
        .any(|d| d.vid == REALTEK && RADIO_PRODUCTS.contains(&d.pid));
    let firmware = has(SENSOR_HUB);
    let count_cameras = !firmware && has(STOCK_AUTOPILOT);
    let fc_link = state
        .state
        .snapshot()
        .is_some_and(|s| s.get("fc_connected") == Some(&Value::Bool(true)));
    let (config, board) = (state.paths.config.clone(), state.board_path.clone());
    let found = offload(move || {
        let host = Host::default();
        let cameras = if count_cameras {
            discover_csi(&SystemHost).len()
        } else {
            0
        };
        Found {
            oled: oled_present(&host),
            buttons: !Board::read(&board).buttons.is_empty(),
            fc_port: host.fc_port(),
            gnss: host.hears_gnss(&Config::read(&config)),
            uplink: !host.uplinks().is_empty(),
            hub: (cameras >= MIN_VISOR_CAMERAS).then_some(Hub::AutopilotWithCameras),
            hostname: ados_protocol::reach::system_hostname().unwrap_or_default(),
            ..Found::default()
        }
    })
    .await
    .unwrap_or_default();
    Found {
        radio,
        fc_link,
        hub: if firmware {
            Some(Hub::Firmware)
        } else {
            found.hub
        },
        ..found
    }
}

/// Run every probe now and replace the stored detection.
pub async fn detect(state: &AppState) -> Detection {
    let recorded = ados_config::read_profile_conf_value(&state.pairing_paths.profile_conf);
    let found = probe(state).await;
    let detection = decide(&found, recorded.as_deref().and_then(WizardProfile::parse));
    tracing::debug!(?found, ?detection, "profile detected");
    let path = snapshot_path(&state.paths.run_dir);
    if let Err(error) = write_json_atomic(&path, &detection, 0o644) {
        tracing::warn!(%error, "profile detection not stored");
    }
    detection
}

fn snapshot_path(run_dir: &Path) -> std::path::PathBuf {
    run_dir.join(ados_protocol::paths::PROFILE_DETECT_JSON)
}

/// The stored detection, or `None` when there is none that reads.
fn stored(run_dir: &Path) -> Option<Detection> {
    read_fresh_from(&snapshot_path(run_dir), "profile-detect", SystemTime::now()).fresh()
}

/// The stored detection; the probes run when nothing is stored yet.
pub async fn current(state: &AppState) -> Detection {
    match stored(&state.paths.run_dir) {
        Some(detection) => detection,
        None => detect(state).await,
    }
}

#[cfg(test)]
mod tests;
