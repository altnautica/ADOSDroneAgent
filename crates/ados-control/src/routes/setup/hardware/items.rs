//! One function per row of the hardware check. What an operator reads.

use std::collections::BTreeMap;

use super::facts::{Facts, Hdmi};
use super::panel::Panel;
use crate::routes::setup::detect::host::Uplink;
use crate::routes::setup::model::{HardwareCheckItem, HardwareState as State};

fn row(id: &str, label: &str, state: State, detail: impl Into<String>) -> HardwareCheckItem {
    HardwareCheckItem {
        id: id.into(),
        label: label.into(),
        required: false,
        state,
        detail: detail.into(),
        fix_hint: String::new(),
    }
}

impl HardwareCheckItem {
    fn required(self) -> Self {
        self.required_if(true)
    }

    fn required_if(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    fn fix(mut self, hint: &str) -> Self {
        self.fix_hint = hint.into();
        self
    }
}

pub fn board(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "Companion compute";
    match &facts.board.identity {
        Some(b) => row(
            "board",
            LABEL,
            State::Ok,
            format!(
                "{} ({}). {} cores, {} MB RAM, tier {}.",
                b.name, b.model, b.cpu_cores, b.ram_mb, b.tier
            ),
        ),
        None => row(
            "board",
            LABEL,
            State::Warning,
            "The board fingerprint is not published yet.",
        )
        .fix("Start the agent: its supervisor publishes /run/ados/board.json at startup."),
    }
    .required()
}

fn firmware_name(token: Option<&str>) -> Option<&'static str> {
    let token = token?.trim().to_lowercase();
    match token.as_str() {
        "px4" => Some("PX4"),
        "betaflight" => Some("Betaflight"),
        "inav" => Some("iNav"),
        t if t.starts_with("ardupilot") => Some("ArduPilot"),
        _ => None,
    }
}

pub fn flight_controller(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "Flight controller";
    let fc = &facts.fc;
    let item = if fc.connected || fc.reachable {
        let msp = fc.variant.is_some();
        let mut detail = String::from(if msp { "MSP" } else { "MAVLink" });
        if let Some(port) = &fc.port {
            detail += &format!(" on {port}");
        }
        if let Some(baud) = fc.baud.filter(|b| *b > 0) {
            detail += &format!(" @ {baud} baud");
        }
        let firmware = fc.firmware.as_deref();
        let speaks_msp = msp || matches!(firmware, Some("betaflight" | "inav"));
        let label = match firmware_name(firmware).or(firmware_name(fc.variant.as_deref())) {
            Some(name) if speaks_msp => format!("{LABEL} · {name} (MSP)"),
            Some(name) => format!("{LABEL} · {name}"),
            None => LABEL.to_string(),
        };
        row("fc", &label, State::Ok, detail)
    } else if facts.fc_serial {
        row(
            "fc",
            LABEL,
            State::Warning,
            "Serial device present but the flight controller is not responding yet.",
        )
        .fix("Confirm the FC is powered and the baud rate is correct.")
    } else {
        row(
            "fc",
            LABEL,
            State::Missing,
            "No flight controller serial device detected.",
        )
        .fix("Connect the FC USB cable to the companion and re-check.")
    };
    item.required()
}

pub fn camera(facts: &Facts) -> HardwareCheckItem {
    let Some(first) = facts.cameras.first() else {
        return row(
            "camera",
            "Camera",
            State::Missing,
            "No CSI or USB camera detected.",
        )
        .fix("Plug in a USB UVC camera or attach a MIPI CSI module.")
        .required();
    };
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for cam in &facts.cameras {
        *kinds.entry(&cam.camera_type).or_default() += 1;
    }
    let kinds: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
    let mut detail = format!(
        "{} detected ({}). Primary: {}",
        facts.cameras.len(),
        kinds.join(", "),
        first.name
    );
    if !first.device_path.is_empty() {
        detail += &format!(" at {}", first.device_path);
    }
    row("camera", "Camera", State::Ok, detail).required()
}

/// The long-range radio, which a ground station cannot do without.
pub fn radio(facts: &Facts, required: bool) -> HardwareCheckItem {
    const LABEL: &str = "WFB radio adapter";
    if facts.radios.is_empty() {
        let state = if required {
            State::Missing
        } else {
            State::Warning
        };
        let detail = "No RTL8812-class WFB adapter detected on USB.";
        return row("radio_wfb", LABEL, state, detail)
            .fix("Plug in an RTL8812EU/AU USB adapter.")
            .required_if(required);
    }
    let mut kinds: Vec<&str> = facts
        .radios
        .iter()
        .map(|d| d.description.as_str())
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    let count = facts.radios.len();
    let detail = format!("{count} adapter(s) detected: {}", kinds.join(", "));
    row("radio_wfb", LABEL, State::Ok, detail).required_if(required)
}

/// The second radio a mesh role links its peers with.
pub fn mesh_dongle(facts: &Facts, required: bool) -> HardwareCheckItem {
    const LABEL: &str = "Mesh second-radio dongle";
    let item = if facts.radios.len() >= 2 {
        row(
            "mesh_dongle",
            LABEL,
            State::Ok,
            "Two RTL8812-class WFB adapters detected. Eligible for batman-adv mesh.",
        )
    } else {
        let state = if required {
            State::Missing
        } else {
            State::Warning
        };
        let detail = "Fewer than two RTL8812-class WFB adapters detected.";
        row("mesh_dongle", LABEL, state, detail)
            .fix("Mesh roles need two RTL8812-class USB adapters.")
    };
    item.required_if(required)
}

pub fn oled(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "OLED display";
    if facts.oled {
        let detail = "SSD1306/SH1106 detected on I2C bus 1.";
        return row("oled", LABEL, State::Ok, detail);
    }
    let detail = "No OLED detected at I2C 0x3C/0x3D.";
    row("oled", LABEL, State::Warning, detail)
        .fix("Optional. Status webapp still works without it.")
}

pub fn panel(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "Local display (SPI LCD)";
    match &facts.panel {
        Panel::NotConfigured => row(
            "display",
            LABEL,
            State::Unknown,
            "No /etc/ados/display.conf — no LCD provisioned for this board.",
        )
        .fix(
            "Optional. Plug a supported SPI LCD and rerun the install with --upgrade to provision \
             the device-tree overlay.",
        ),
        Panel::NotBound { id, expected } => row(
            "display",
            LABEL,
            State::Warning,
            format!(
                "{id} provisioned but no SPI LCD framebuffer is bound ({expected}). Reboot to \
                 load the overlay if the install just ran."
            ),
        )
        .fix("Run `sudo reboot`. The kernel binds the panel at boot."),
        Panel::Bound { detail, .. } => row("display", LABEL, State::Ok, detail),
    }
}

pub fn buttons(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "Front-panel buttons";
    let pins: Vec<String> = facts.board.buttons.iter().map(u32::to_string).collect();
    if pins.is_empty() {
        let detail = "This board declares no front-panel buttons.";
        return row("buttons", LABEL, State::Unknown, detail)
            .fix("Optional. The status webapp works without them.");
    }
    let detail = format!(
        "This board declares front-panel buttons on GPIO {}. Whether buttons are wired to them \
         cannot be checked.",
        pins.join(", ")
    );
    row("buttons", LABEL, State::Unknown, detail)
        .fix("Optional. Press each button and watch the OLED menu respond.")
}

pub fn joystick(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "Joystick / gamepad";
    let found = &facts.joysticks;
    if found.is_empty() {
        let detail = "No /dev/input/js* devices detected.";
        return row("joystick", LABEL, State::Warning, detail)
            .fix("Optional. Plug in a USB gamepad or RC controller.");
    }
    let detail = format!("{} device(s) at {}.", found.len(), found.join(", "));
    row("joystick", LABEL, State::Ok, detail)
}

pub fn hdmi(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "HDMI output";
    let unknown = |detail: &str| row("hdmi", LABEL, State::Unknown, detail);
    match &facts.hdmi {
        Hdmi::Unknown => unknown("DRM sysfs not available on this platform."),
        Hdmi::NoConnector => unknown("No HDMI connector exposed by the kernel on this board."),
        Hdmi::Unplugged => row(
            "hdmi",
            LABEL,
            State::Warning,
            "HDMI port present but no display connected.",
        )
        .fix("Optional. Plug in an HDMI display for the kiosk view."),
        Hdmi::Connected(on) => {
            let detail = format!("Connected on {}.", on.join(", "));
            row("hdmi", LABEL, State::Ok, detail)
        }
    }
}

pub fn uplink(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "Uplink to internet";
    let mut up: Vec<&str> = facts.uplinks.iter().map(|u| Uplink::label(*u)).collect();
    if facts.modem.as_ref().is_some_and(|m| m.online()) {
        up.push("4G");
    }
    if up.is_empty() {
        let detail = "No active uplink detected (ethernet, WiFi, USB tether, or 4G).";
        return row("uplink", LABEL, State::Warning, detail)
            .fix("Optional. Cloud relay and Mission Control pairing need an uplink.");
    }
    let detail = format!("Active via {}.", up.join(", "));
    row("uplink", LABEL, State::Ok, detail)
}

pub fn modem(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "4G LTE modem";
    let Some(modem) = &facts.modem else {
        let detail = "No cellular modem detected by ModemManager.";
        return row("radio_4g", LABEL, State::Missing, detail)
            .fix("Optional. Plug in a USB LTE modem if you need cellular fallback.");
    };
    if !modem.online() {
        let detail = format!("{} present but {}.", modem.name, modem.connection_state);
        return row("radio_4g", LABEL, State::Warning, detail).fix("Check SIM, APN, and signal.");
    }
    let carrier = if modem.operator.is_empty() {
        "carrier"
    } else {
        &modem.operator
    };
    let detail = format!(
        "{} on {carrier}, signal {}%.",
        modem.name, modem.signal_strength
    );
    row("radio_4g", LABEL, State::Ok, detail)
}

pub fn gps(facts: &Facts) -> HardwareCheckItem {
    const LABEL: &str = "GPS receiver";
    if facts.gnss {
        return row("gps", LABEL, State::Ok, "GPS serial device detected.");
    }
    row(
        "gps",
        LABEL,
        State::Warning,
        "GPS auto-detection is best-effort. The FC reports GPS fix/sats over its own telemetry \
         once connected.",
    )
}
