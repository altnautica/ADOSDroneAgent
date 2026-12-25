//! USB devices on this host, categorised by what they are on a drone or a
//! ground station: `lsusb` on Linux, `system_profiler` on macOS.

use std::time::Duration;

use ados_control_core::probe::capture;

/// What a USB device is to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbCategory {
    Fc,
    Radio,
    Camera,
    Gps,
    SensorHub,
    Other,
}

impl UsbCategory {
    /// The category the peripherals listing reports it under.
    pub fn peripheral(self) -> &'static str {
        match self {
            Self::Fc | Self::Gps | Self::SensorHub => "sensor",
            Self::Camera => "camera",
            Self::Radio => "video",
            Self::Other => "compute",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbDevice {
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    pub bus: String,
    /// The device number on its bus; empty where the host does not say.
    pub device: String,
    pub description: String,
    pub category: UsbCategory,
}

/// Vendors whose devices are what the entry says unless an exact id below
/// says otherwise.
const BY_VENDOR: &[(u16, &str, UsbCategory)] = &[
    (0x0403, "FTDI USB-Serial", UsbCategory::Fc),
    (0x0483, "STM32 / Semtech", UsbCategory::Fc),
    (0x10C4, "Silicon Labs CP210x", UsbCategory::Fc),
    (0x067B, "Prolific PL2303", UsbCategory::Fc),
    (0x0BDA, "RTL-SDR / Realtek", UsbCategory::Radio),
    (0x2357, "SiK Radio", UsbCategory::Radio),
    (0x1546, "u-blox GPS", UsbCategory::Gps),
    (0x1209, "Open-Source Hardware (pid.codes)", UsbCategory::Fc),
];

const BY_ID: &[(u16, u16, &str, UsbCategory)] = &[
    (0x0483, 0x5740, "STM32 Virtual COM Port", UsbCategory::Fc),
    (0x0483, 0xDF11, "STM32 DFU Bootloader", UsbCategory::Fc),
    (0x046D, 0x0825, "Logitech Webcam", UsbCategory::Camera),
    (
        0x046D,
        0x082D,
        "Logitech HD Pro Webcam C920",
        UsbCategory::Camera,
    ),
    (0x046D, 0x0843, "Logitech Webcam C930e", UsbCategory::Camera),
    (0x0C45, 0x6366, "Generic USB Camera", UsbCategory::Camera),
    (
        0x0BDA,
        0x8812,
        "RTL8812AU WiFi (Video Link)",
        UsbCategory::Radio,
    ),
    (
        0x0BDA,
        0x881A,
        "RTL8812AU WiFi (Video Link)",
        UsbCategory::Radio,
    ),
    (
        0x0BDA,
        0x881B,
        "RTL8812AU WiFi (Video Link)",
        UsbCategory::Radio,
    ),
    (
        0x0BDA,
        0x881C,
        "RTL8812AU WiFi (Video Link)",
        UsbCategory::Radio,
    ),
    (
        0x0BDA,
        0xB812,
        "RTL8812EU WiFi (Video Link)",
        UsbCategory::Radio,
    ),
    (0x1546, 0x01A8, "u-blox 8 GPS", UsbCategory::Gps),
    (0x1546, 0x01A7, "u-blox 7 GPS", UsbCategory::Gps),
    (0x1209, 0x5741, "SpeedyBee F405 V4", UsbCategory::Fc),
    // The same boards running stock ArduPilot enumerate as 1209:5741.
    (0x1209, 0xAD05, "ADOS Sensor Hub", UsbCategory::SensorHub),
    (0x0EDE, 0x8093, "HZ USB Camera", UsbCategory::Camera),
];

/// What `vid:pid` is, by exact id, then by vendor, then by its reported name.
pub fn categorize(vid: u16, pid: u16, name: &str) -> (String, UsbCategory) {
    if let Some((_, _, what, kind)) = BY_ID.iter().find(|(v, p, ..)| (*v, *p) == (vid, pid)) {
        return (what.to_string(), *kind);
    }
    if let Some((_, what, kind)) = BY_VENDOR.iter().find(|(v, ..)| *v == vid) {
        return (what.to_string(), *kind);
    }
    let lower = name.to_lowercase();
    let camera = ["camera", "webcam", "video", "uvc"]
        .iter()
        .any(|word| lower.contains(word));
    if camera {
        return (name.to_string(), UsbCategory::Camera);
    }
    let what = if name.is_empty() {
        "Unknown USB Device"
    } else {
        name
    };
    (what.to_string(), UsbCategory::Other)
}

fn usb_device(vid: u16, pid: u16, name: &str, bus: &str, device: &str) -> UsbDevice {
    let (description, category) = categorize(vid, pid, name);
    UsbDevice {
        vid,
        pid,
        name: name.to_string(),
        bus: bus.to_string(),
        device: device.to_string(),
        description,
        category,
    }
}

/// `Bus 001 Device 003: ID 0483:5740 STM32 Virtual COM Port`, one per line.
pub fn parse_lsusb(output: &str) -> Vec<UsbDevice> {
    output.lines().filter_map(parse_lsusb_line).collect()
}

fn parse_lsusb_line(line: &str) -> Option<UsbDevice> {
    let (bus, rest) = line.trim().strip_prefix("Bus ")?.split_once(" Device ")?;
    let (number, rest) = rest.split_once(':')?;
    let rest = rest.trim_start().strip_prefix("ID ")?.trim_start();
    let (id, name) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let (vid, pid) = id.split_once(':')?;
    let hex = |s: &str| (s.len() == 4).then(|| u16::from_str_radix(s, 16).ok())?;
    Some(usb_device(
        hex(vid)?,
        hex(pid)?,
        name.trim(),
        bus.trim(),
        number.trim(),
    ))
}

/// `system_profiler SPUSBDataType`: indented blocks titled by the device name,
/// each carrying its ids and location.
pub fn parse_system_profiler(output: &str) -> Vec<UsbDevice> {
    let mut out = Vec::new();
    let (mut name, mut vid, mut pid, mut bus) = (String::new(), 0u16, 0u16, String::new());
    let mut flush = |name: &str, vid: u16, pid: u16, bus: &str| {
        if vid != 0 && pid != 0 {
            out.push(usb_device(vid, pid, name, bus, ""));
        }
    };
    let hex = |line: &str, label: &str| -> Option<String> {
        let (_, rest) = line.split_once(label)?;
        let digits = rest.trim_start().strip_prefix("0x")?;
        let end = digits
            .find(|c: char| !c.is_ascii_hexdigit())
            .unwrap_or(digits.len());
        Some(digits[..end].to_string())
    };
    for line in output.lines() {
        let indent = line.len() - line.trim_start().len();
        if let (Some(title), 4..=12) = (line.trim().strip_suffix(':'), indent) {
            flush(&name, vid, pid, &bus);
            (name, vid, pid, bus) = (title.to_string(), 0, 0, String::new());
            continue;
        }
        if let Some(v) = hex(line, "Vendor ID:") {
            vid = u16::from_str_radix(&v, 16).unwrap_or(0);
        } else if let Some(v) = hex(line, "Product ID:") {
            pid = u16::from_str_radix(&v, 16).unwrap_or(0);
        } else if let Some(v) = hex(line, "Location ID:") {
            bus = v;
        }
    }
    flush(&name, vid, pid, &bus);
    out
}

/// The USB devices attached now; empty when the host cannot list them.
pub async fn discover() -> Vec<UsbDevice> {
    if cfg!(target_os = "macos") {
        let args = ["SPUSBDataType"];
        let out = capture("system_profiler", &args, Duration::from_secs(15)).await;
        parse_system_profiler(out.text())
    } else {
        parse_lsusb(capture("lsusb", &[], Duration::from_secs(10)).await.text())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_categorised_by_id_then_vendor_then_name() {
        let kind = |vid, pid, name| categorize(vid, pid, name).1;
        assert_eq!(kind(0x0403, 0x6001, ""), UsbCategory::Fc);
        assert_eq!(kind(0x0BDA, 0x2838, ""), UsbCategory::Radio);
        assert_eq!(kind(0x1546, 0x01A8, ""), UsbCategory::Gps);
        assert_eq!(kind(0x046D, 0x082D, ""), UsbCategory::Camera);
        assert_eq!(kind(0xFFFF, 1, "Integrated Webcam"), UsbCategory::Camera);
        // The hub firmware is a hub; the same board on ArduPilot is an FC.
        assert_eq!(kind(0x1209, 0xAD05, ""), UsbCategory::SensorHub);
        assert_eq!(kind(0x1209, 0x5741, ""), UsbCategory::Fc);
        let unknown = categorize(0xFFFF, 1, "");
        assert_eq!(unknown, ("Unknown USB Device".into(), UsbCategory::Other));
    }

    #[test]
    fn lsusb_lines_parse_and_malformed_ones_are_skipped() {
        let out = parse_lsusb(
            "Bus 001 Device 003: ID 0483:5740 STM32 Virtual COM Port\n\
             garbage\n\
             Bus 002 Device 001: ID 1d6b:0003\n",
        );
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].vid, out[0].pid), (0x0483, 0x5740));
        assert_eq!(
            (out[0].bus.as_str(), out[0].device.as_str()),
            ("001", "003")
        );
        assert_eq!(out[0].name, "STM32 Virtual COM Port");
        assert_eq!(out[1].name, "");
        assert!(parse_lsusb("").is_empty());
    }

    #[test]
    fn system_profiler_blocks_parse() {
        let text = "USB:\n\n    USB 3.1 Bus:\n\n        HD Pro Webcam C920:\n\n          \
                    Product ID: 0x082d\n          Vendor ID: 0x046d  (Logitech Inc.)\n          \
                    Location ID: 0x14200000 / 3\n";
        let out = parse_system_profiler(text);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "HD Pro Webcam C920");
        assert_eq!(out[0].category, UsbCategory::Camera);
        assert_eq!(out[0].bus, "14200000");
        assert!(parse_system_profiler("").is_empty());
    }
}
