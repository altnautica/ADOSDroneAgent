//! Which radios can host the hotspot.

use super::phy::PhyCaps;
use super::WirelessIface;

/// A radio that can host a hotspot, and what it can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApCandidate {
    pub iface: WirelessIface,
    pub caps: PhyCaps,
}

/// A sort key that orders USB port paths as a person reads them (`1-1.2` before
/// `1-1.10`), with a radio that is not on USB last.
pub fn usb_order(path: Option<&str>) -> (bool, Vec<u32>) {
    let numbers = path
        .unwrap_or_default()
        .split(['-', '.'])
        .filter_map(|n| n.parse().ok())
        .collect();
    (path.is_none(), numbers)
}

/// The radios that can host a hotspot, in USB port order. Pure.
///
/// A radio qualifies when `iw phy` (parsed into `phys`) says it supports access
/// point mode and lists a channel it may transmit on first, and it is not the
/// flight radio. An interface whose wiphy is not in `phys` is left out: nothing
/// is known about what it can do.
pub fn ap_candidates(
    ifaces: &[WirelessIface],
    phys: &[PhyCaps],
    radio_iface: Option<&str>,
) -> Vec<ApCandidate> {
    let mut out: Vec<ApCandidate> = ifaces
        .iter()
        .filter(|iface| !iface.is_flight_radio(radio_iface))
        .filter_map(|iface| {
            let caps = phys.iter().find(|p| Some(&p.name) == iface.phy.as_ref())?;
            (caps.ap && (caps.hosts_5ghz() || caps.hosts_2ghz())).then(|| ApCandidate {
                iface: iface.clone(),
                caps: caps.clone(),
            })
        })
        .collect();
    out.sort_by_cached_key(|c| (usb_order(c.iface.usb_path.as_deref()), c.iface.name.clone()));
    out
}
