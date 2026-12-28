//! What tells one box from another: the board's serial number, and the
//! permanent addresses of its built-in network ports.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ados_protocol::netif;
use serde::{Deserialize, Serialize};

/// Serial numbers a vendor left at its default, in lower case. Every unit of
/// the model carries the same one.
const PLACEHOLDERS: &[&str] = &[
    "0123456789",
    "123456789",
    "1234567890",
    "default string",
    "invalid",
    "none",
    "not applicable",
    "not specified",
    "oem",
    "system serial number",
    "to be filled by o.e.m.",
    "unknown",
];

/// How two fingerprints relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    Same,
    Different,
    /// They have no kind of identifier in common.
    Unknown,
}

/// The identifiers of one box.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Hardware {
    /// Serial number by where it was read.
    #[serde(default)]
    pub(super) serials: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) macs: BTreeSet<String>,
}

impl Hardware {
    /// The fingerprint at `path`; a damaged one is none.
    pub(super) fn load(path: &Path) -> Option<Self> {
        let found: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (!found.is_empty()).then_some(found)
    }

    pub(super) fn store(&self, path: &Path) -> std::io::Result<()> {
        ados_protocol::sidecar::write_json_atomic(path, self, 0o600)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.serials.is_empty() && self.macs.is_empty()
    }

    /// Whether a serial number both name changed.
    pub(super) fn serial_differs(&self, now: &Self) -> bool {
        self.serials
            .iter()
            .any(|(source, serial)| now.serials.get(source).is_some_and(|s| s != serial))
    }

    /// One identifier in common is the same box: a network card gets replaced,
    /// and a firmware update can rewrite a serial number. It takes identifiers
    /// of the same kind on both sides, none of them shared, to be another.
    pub(super) fn compare(&self, now: &Self) -> Verdict {
        let same_serial = self
            .serials
            .iter()
            .any(|(source, serial)| now.serials.get(source) == Some(serial));
        if same_serial || !self.macs.is_disjoint(&now.macs) {
            return Verdict::Same;
        }
        let ports_on_both = !self.macs.is_empty() && !now.macs.is_empty();
        if self.serial_differs(now) || ports_on_both {
            Verdict::Different
        } else {
            Verdict::Unknown
        }
    }

    /// Both readings of one box: a port that came up late, or a serial that
    /// could not be read before, is known from then on.
    pub(super) fn merged(mut self, now: Self) -> Self {
        self.serials.extend(now.serials);
        self.macs.extend(now.macs);
        self
    }
}

/// Where the identifiers are read.
pub(super) struct HardwareSources {
    /// `/proc/device-tree`.
    pub(super) device_tree: PathBuf,
    /// `/sys/class/dmi/id`.
    pub(super) dmi: PathBuf,
    /// `/sys/class/net`.
    pub(super) net: PathBuf,
}

impl HardwareSources {
    pub(super) fn live() -> Self {
        Self {
            device_tree: PathBuf::from("/proc/device-tree"),
            dmi: PathBuf::from("/sys/class/dmi/id"),
            net: PathBuf::from("/sys/class/net"),
        }
    }

    pub(super) fn read(&self) -> Hardware {
        let serials = [
            ("device-tree", self.device_tree.join("serial-number")),
            ("product", self.dmi.join("product_serial")),
            ("board", self.dmi.join("board_serial")),
        ]
        .into_iter()
        .filter_map(|(source, path)| Some((source.to_string(), usable_serial(&path)?)))
        .collect();
        let macs = netif::list_wired_in(&self.net)
            .into_iter()
            .filter(|port| netif::usb_vid_pid_in(&self.net, port).is_none())
            .filter_map(|port| permanent_mac(&self.net.join(port)))
            .collect();
        Hardware { serials, macs }
    }
}

/// The serial number in `path`, unless it is one every unit has.
fn usable_serial(path: &Path) -> Option<String> {
    let raw = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let serial = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    let first = serial.chars().next()?;
    let real = serial.len() >= 4
        && serial.chars().any(|c| c != first)
        && !PLACEHOLDERS.contains(&serial.to_ascii_lowercase().as_str());
    real.then(|| serial.to_string())
}

/// The address the port was built with. One that was set or made up
/// (`addr_assign_type` not 0, or locally administered) is no fingerprint: a
/// pinned address travels with the card.
fn permanent_mac(port: &Path) -> Option<String> {
    let read = |name: &str| std::fs::read_to_string(port.join(name)).ok();
    if read("addr_assign_type")?.trim() != "0" {
        return None;
    }
    let mac = read("address")?.trim().to_ascii_lowercase();
    let first = u8::from_str_radix(mac.get(..2)?, 16).ok()?;
    let made_up = first & 0b10 != 0 || mac.bytes().all(|b| matches!(b, b'0' | b':'));
    (!made_up).then_some(mac)
}
