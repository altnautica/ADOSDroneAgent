//! Everything the hardware rows are made from, gathered once per sweep.

use std::path::Path;

use ados_control_core::probe::offload;
use ados_control_core::state::AppState;
use ados_hal_probe::probe::cameras::{discover_cameras, DiscoveredCamera};
use serde_json::Value;

use super::panel::{self, Panel};
use crate::routes::peripherals::modem::{self, Modem};
use crate::routes::peripherals::usb::{self, UsbCategory, UsbDevice};
use crate::routes::setup::board::Board;
use crate::routes::setup::detect::host::{names, trimmed, Host, Uplink};
use crate::routes::setup::detect::oled_present;
use crate::routes::setup::model::WizardProfile;
use crate::routes::setup::Config;

/// The flight controller as the router reports it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fc {
    /// A MAVLink heartbeat is arriving.
    pub connected: bool,
    pub port: Option<String>,
    pub baud: Option<i64>,
    /// The MSP firmware that answered, when it is one.
    pub variant: Option<String>,
    pub firmware: Option<String>,
    /// It answers: MAVLink is alive, or an MSP controller identified itself.
    /// The latter can be flown although it never sends a heartbeat.
    pub reachable: bool,
}

impl Fc {
    pub fn from_state(state: &AppState) -> Self {
        state
            .state
            .snapshot()
            .map_or_else(Self::default, |s| Self::from_snapshot(&s))
    }

    pub fn from_snapshot(snapshot: &Value) -> Self {
        let on = |key: &str| snapshot[key] == Value::Bool(true);
        let text = |key: &str| {
            snapshot[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let variant = text("fc_variant");
        let answers = variant.is_some() || snapshot["fc_link_hint"] == "msp_detected";
        Self {
            connected: on("fc_connected"),
            port: text("fc_port"),
            baud: snapshot["fc_baud"].as_i64(),
            reachable: on("mavlink_alive") || (on("transport_open") && answers),
            firmware: text("fc_firmware").filter(|f| f != "unknown"),
            variant,
        }
    }
}

/// The HDMI connectors the kernel exposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hdmi {
    /// No DRM on this platform.
    Unknown,
    NoConnector,
    Unplugged,
    Connected(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct Facts {
    pub board: Board,
    pub fc: Fc,
    /// A USB serial device sits on a flight-controller port.
    pub fc_serial: bool,
    pub cameras: Vec<DiscoveredCamera>,
    /// The long-range radio adapters on USB.
    pub radios: Vec<UsbDevice>,
    pub modem: Option<Modem>,
    pub uplinks: Vec<Uplink>,
    pub gnss: bool,
    pub oled: bool,
    pub panel: Panel,
    pub hdmi: Hdmi,
    pub joysticks: Vec<String>,
}

impl Facts {
    /// Probe for the rows `profile` shows; what it does not show is left
    /// unprobed.
    pub async fn gather(state: &AppState, profile: WizardProfile) -> Self {
        let ground = profile == WizardProfile::GroundStation;
        let fc = Fc::from_state(state);
        let (config, sidecar) = (state.paths.config.clone(), state.board_path.clone());
        let conf = state.paths.etc_dir.join("display.conf");
        let host = offload(move || {
            let host = Host::default();
            Self {
                board: Board::read(&sidecar),
                fc: Fc::default(),
                fc_serial: !ground && host.fc_port().is_some(),
                cameras: if ground {
                    Vec::new()
                } else {
                    discover_cameras()
                },
                radios: Vec::new(),
                modem: None,
                uplinks: host.uplinks(),
                gnss: !ground && host.hears_gnss(&Config::read(&config)),
                oled: profile != WizardProfile::Drone && oled_present(&host),
                panel: panel::read(&host, &conf),
                hdmi: hdmi(&host.sys.join("class/drm")),
                joysticks: joysticks(&host.dev.join("input")),
            }
        });
        let (host, usb, modem) = tokio::join!(host, usb::discover(), modem::detect());
        let mut facts = host.unwrap_or_else(Self::nothing);
        facts.fc = fc;
        facts.modem = modem;
        facts.radios = usb;
        facts.radios.retain(|d| d.category == UsbCategory::Radio);
        facts
    }

    /// A host on which nothing was found.
    pub fn nothing() -> Self {
        Self {
            board: Board::default(),
            fc: Fc::default(),
            fc_serial: false,
            cameras: Vec::new(),
            radios: Vec::new(),
            modem: None,
            uplinks: Vec::new(),
            gnss: false,
            oled: false,
            panel: Panel::NotConfigured,
            hdmi: Hdmi::Unknown,
            joysticks: Vec::new(),
        }
    }
}

fn hdmi(drm: &Path) -> Hdmi {
    if !drm.is_dir() {
        return Hdmi::Unknown;
    }
    let mut connectors = names(drm);
    connectors.retain(|n| n.to_uppercase().contains("HDMI"));
    if connectors.is_empty() {
        return Hdmi::NoConnector;
    }
    connectors.retain(|n| {
        trimmed(&drm.join(n).join("status")).is_some_and(|s| s.eq_ignore_ascii_case("connected"))
    });
    if connectors.is_empty() {
        Hdmi::Unplugged
    } else {
        Hdmi::Connected(connectors)
    }
}

fn joysticks(input: &Path) -> Vec<String> {
    names(input)
        .into_iter()
        .filter(|n| n.starts_with("js"))
        .map(|n| input.join(n).display().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::setup::detect::host::tests::{empty, put};
    use serde_json::json;

    #[test]
    fn an_msp_controller_is_reachable_without_a_heartbeat() {
        let reachable = |s: Value| Fc::from_snapshot(&s).reachable;
        assert!(reachable(json!({"mavlink_alive": true})));
        assert!(reachable(
            json!({"transport_open": true, "fc_variant": "BTFL"})
        ));
        assert!(reachable(
            json!({"transport_open": true, "fc_link_hint": "msp_detected"})
        ));
        assert!(!reachable(
            json!({"transport_open": false, "fc_variant": "BTFL"})
        ));
        assert!(!reachable(json!({"transport_open": true})));
        assert!(!reachable(json!({})));
        let fc = Fc::from_snapshot(&json!({"fc_firmware": "unknown", "fc_port": ""}));
        assert_eq!((fc.firmware, fc.port), (None, None));
    }

    #[test]
    fn hdmi_is_read_per_connector() {
        let (_dir, host) = empty();
        let drm = host.sys.join("class/drm");
        assert_eq!(hdmi(&drm), Hdmi::Unknown);
        put(drm.join("card0-DP-1/status"), "connected\n");
        assert_eq!(hdmi(&drm), Hdmi::NoConnector);
        put(drm.join("card0-HDMI-A-1/status"), "disconnected\n");
        assert_eq!(hdmi(&drm), Hdmi::Unplugged);
        put(drm.join("card0-HDMI-A-2/status"), "connected\n");
        assert_eq!(hdmi(&drm), Hdmi::Connected(vec!["card0-HDMI-A-2".into()]));
    }
}
