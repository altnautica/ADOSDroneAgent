//! When the hotspot stops being a first-boot lifeline.
//!
//! The lifeline was made for one owner's laptop next to a fresh unit. A ground
//! station that has given out a join file, or holds a drone, has a network full
//! of drones and of people with its passphrase instead. That moment is recorded
//! by the station's join key ([`STATION_KEY_FILE`]), which outlives the invite,
//! the drones and a restart, and is cleared only when the station is reset.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use super::{Arrival, CallerClass};
use crate::fleet_join::STATION_KEY_FILE;

/// The agent's address on its own hotspot, a /24.
pub const HOTSPOT_ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// Whether drones join this ground station's fleet over its hotspot.
pub fn hotspot_serves_fleet() -> bool {
    serves_fleet_by(Path::new(STATION_KEY_FILE))
}

/// Whether there is a station key at `path`. Only a file known to be absent
/// says no: one that cannot be looked at may be there.
fn serves_fleet_by(path: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// `class` as it stands now: a caller from the hotspot is a
/// [`CallerClass::FleetHotspot`] once the hotspot serves a fleet, whatever its
/// address made it before. A session that outlives its request is judged again
/// with this.
pub fn fleet_aware(class: CallerClass, arrival: &Arrival) -> CallerClass {
    judged(class, arrival, hotspot_serves_fleet)
}

fn judged(
    class: CallerClass,
    arrival: &Arrival,
    serves_fleet: impl FnOnce() -> bool,
) -> CallerClass {
    let local_trust = matches!(class, CallerClass::Lifeline | CallerClass::OperatorLan);
    if local_trust && may_be_from_hotspot(arrival) && serves_fleet() {
        CallerClass::FleetHotspot
    } else {
        class
    }
}

/// Whether `arrival` may have come in over the hotspot. A client there picks its
/// own address and may call any address of this node, so more than the ordinary
/// case counts:
///
/// - it reached the hotspot's address, whatever address it claims;
/// - it claims an address of the hotspot's network, whichever address it reached;
/// - an IPv6 link-local peer sits on the hotspot's interface;
/// - it claims an IPv4 link-local address although this node reaches it from an
///   ordinary one. A real one is on a cable whose two ends are both link-local.
fn may_be_from_hotspot(arrival: &Arrival) -> bool {
    let v4 = |ip: Option<IpAddr>| match ip?.to_canonical() {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    };
    let (peer, local) = (v4(arrival.peer), v4(arrival.local));
    let on_hotspot_net = |ip: Ipv4Addr| ip.octets()[..3] == HOTSPOT_ADDR.octets()[..3];
    local == Some(HOTSPOT_ADDR)
        || arrival.lifeline_link == Some(HOTSPOT_ADDR)
        || peer.is_some_and(on_hotspot_net)
        || (peer.is_some_and(|p| p.is_link_local()) && !local.is_some_and(|l| l.is_link_local()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrival(peer: &str, local: Option<&str>) -> Arrival {
        Arrival {
            peer: Some(peer.parse().unwrap()),
            local: local.map(|l| l.parse().unwrap()),
            lifeline_link: None,
        }
    }

    fn class(arrival: &Arrival, serves_fleet: bool) -> CallerClass {
        let by_address = super::super::class_by_address(arrival, |_| None, &[]);
        judged(by_address, arrival, || serves_fleet)
    }

    #[test]
    fn the_hotspot_is_a_lifeline_until_it_serves_a_fleet() {
        let v6 = Arrival {
            lifeline_link: Some(HOTSPOT_ADDR),
            ..arrival("fe80::2", Some("fe80::1"))
        };
        for from in [
            arrival("192.168.4.21", Some("192.168.4.1")),
            arrival("::ffff:192.168.4.21", Some("::ffff:192.168.4.1")),
            // An address of its own choosing.
            arrival("10.0.0.9", Some("192.168.4.1")),
            v6,
        ] {
            assert_eq!(class(&from, false), CallerClass::Lifeline, "{from:?}");
            assert_eq!(class(&from, true), CallerClass::FleetHotspot, "{from:?}");
        }
    }

    /// A hotspot client that calls the station's LAN or USB address is no
    /// operator either, and one that forges a link-local source is no lifeline.
    #[test]
    fn a_hotspot_client_gains_nothing_by_another_address() {
        for (peer, local) in [
            ("192.168.4.21", Some("192.168.1.20")),
            ("192.168.4.21", Some("192.168.7.1")),
            ("192.168.4.21", None),
            ("169.254.3.4", Some("192.168.1.20")),
            ("169.254.3.4", None),
        ] {
            let from = arrival(peer, local);
            assert_eq!(class(&from, true), CallerClass::FleetHotspot, "{from:?}");
        }
    }

    #[test]
    fn the_box_its_own_lan_and_its_cables_keep_their_trust() {
        let usb_v6 = Arrival {
            lifeline_link: Some(Ipv4Addr::new(192, 168, 7, 1)),
            ..arrival("fe80::2", Some("fe80::1"))
        };
        for (from, want) in [
            (arrival("127.0.0.1", Some("127.0.0.1")), CallerClass::OnBox),
            (
                arrival("192.168.1.50", Some("192.168.1.20")),
                CallerClass::OperatorLan,
            ),
            (
                arrival("192.168.7.42", Some("192.168.7.1")),
                CallerClass::Lifeline,
            ),
            (
                arrival("169.254.3.4", Some("169.254.9.9")),
                CallerClass::Lifeline,
            ),
            (usb_v6, CallerClass::Lifeline),
            (
                arrival("fe80::2", Some("fe80::1")),
                CallerClass::OperatorLan,
            ),
            (
                arrival("203.0.113.5", Some("192.168.4.1")),
                CallerClass::Remote,
            ),
        ] {
            assert_eq!(class(&from, true), want, "{from:?}");
        }
    }

    #[test]
    fn the_station_key_is_what_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("fleet-station.key");
        assert!(!serves_fleet_by(&key));
        std::fs::write(&key, "").unwrap();
        assert!(serves_fleet_by(&key));
        // Not a folder, so whether the key is there cannot be told.
        assert!(serves_fleet_by(&key.join("inside")));
    }
}
