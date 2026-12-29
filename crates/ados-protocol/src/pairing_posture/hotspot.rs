//! When a network the drones join stops being the owner's.
//!
//! The hotspot was made a lifeline for one owner's laptop next to a fresh unit.
//! A ground station that has given out a join file, or holds a drone, has a
//! network full of drones and of people with its passphrase instead. That moment
//! is recorded by the station's join key ([`STATION_KEY_FILE`]), which outlives
//! the invite, the drones and a restart, and is cleared only when the station is
//! reset.
//!
//! The operator's router is the same kind of network once its passphrase is kept
//! here to go into join files ([`FLEET_ROUTER_PSK_FILE`]). That file stays when
//! the router is switched off, since those who know the passphrase stay too.
//!
//! A drone that waits to join is on such a network before it has an owner:
//! whoever claimed it there would hold the very key it then registers with the
//! ground station. So neither network is trusted while it keeps a join file
//! ([`PENDING_FILE`]), which it does until it is paired. The join needs nothing
//! from the network: the drone asks the ground station and pairs itself.

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use super::{is_link_local_v6, is_rfc1918_v4, Arrival, CallerClass, USB_ADDR};
use crate::fleet_join::{FLEET_ROUTER_PSK_FILE, PENDING_FILE, STATION_KEY_FILE};

/// The agent's address on its own hotspot, a /24.
pub const HOTSPOT_ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// Whether `ip` is in the hotspot's network. A drone registered at any other
/// address is on the operator's router.
pub fn is_hotspot_addr(ip: Ipv4Addr) -> bool {
    same_24(ip, HOTSPOT_ADDR)
}

fn same_24(a: Ipv4Addr, b: Ipv4Addr) -> bool {
    a.octets()[..3] == b.octets()[..3]
}

/// Whether drones join this ground station's fleet over its hotspot.
pub fn hotspot_serves_fleet() -> bool {
    may_exist(Path::new(STATION_KEY_FILE))
}

/// Whether join files of this ground station may carry the router's passphrase.
fn router_known() -> bool {
    may_exist(Path::new(FLEET_ROUTER_PSK_FILE))
}

/// Whether this drone waits to join a fleet.
fn waits_to_join() -> bool {
    may_exist(Path::new(PENDING_FILE))
}

/// Whether there is a file at `path`. Only one known to be absent says no: one
/// that cannot be looked at may be there.
fn may_exist(path: &Path) -> bool {
    !matches!(
        std::fs::symlink_metadata(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// `class` as it stands now: a caller from the hotspot or the router is a
/// [`CallerClass::FleetHotspot`] once that network serves a fleet or this drone
/// waits to join one, whatever its address made it before. A session that
/// outlives its request is judged again with this.
pub fn fleet_aware(class: CallerClass, arrival: &Arrival) -> CallerClass {
    judged(
        class,
        arrival,
        hotspot_serves_fleet,
        router_known,
        waits_to_join,
    )
}

fn judged(
    class: CallerClass,
    arrival: &Arrival,
    serves_fleet: impl FnOnce() -> bool,
    router_known: impl FnOnce() -> bool,
    waits_to_join: impl FnOnce() -> bool,
) -> CallerClass {
    if !matches!(class, CallerClass::Lifeline | CallerClass::OperatorLan) {
        return class;
    }
    let from_drones = if may_be_from_hotspot(arrival) {
        serves_fleet() || (!calls_itself(arrival) && waits_to_join())
    } else {
        may_be_from_router(class, arrival)
            && ((router_known() && serves_fleet()) || waits_to_join())
    };
    if from_drones {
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
    let (peer, local) = (v4(arrival.peer), v4(arrival.local));
    local == Some(HOTSPOT_ADDR)
        || arrival.lifeline_link == Some(HOTSPOT_ADDR)
        || peer.is_some_and(is_hotspot_addr)
        || (peer.is_some_and(|p| p.is_link_local()) && !local.is_some_and(|l| l.is_link_local()))
}

/// Whether `arrival`, a `class` of local trust, may have come in over the
/// router. Which wired network that is changes with the cabling, so every
/// private one counts, but not the operator's tailnet. A private address outside
/// the USB cable's own network that calls the USB address is no cable either.
/// This computer calling its own address on the router is not its client. Other
/// IPv6 addresses need no rule: they are [`CallerClass::Remote`] anyway.
fn may_be_from_router(class: CallerClass, arrival: &Arrival) -> bool {
    if calls_itself(arrival) {
        return false;
    }
    let on_lan = class == CallerClass::OperatorLan;
    match v4(arrival.peer) {
        Some(peer) => is_rfc1918_v4(peer.octets()) && (on_lan || !same_24(peer, USB_ADDR)),
        None => on_lan && arrival.peer.is_some_and(is_link_local_v6),
    }
}

/// Whether the caller's address is the one it reached, so it is this computer. An
/// answer to anyone else who claims that address never leaves the computer.
fn calls_itself(arrival: &Arrival) -> bool {
    let canonical = |ip: Option<IpAddr>| ip.map(|ip| ip.to_canonical());
    arrival.peer.is_some() && canonical(arrival.peer) == canonical(arrival.local)
}

fn v4(ip: Option<IpAddr>) -> Option<Ipv4Addr> {
    match ip?.to_canonical() {
        IpAddr::V4(v4) => Some(v4),
        IpAddr::V6(_) => None,
    }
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

    fn by_address(arrival: &Arrival) -> CallerClass {
        let tailnet = ["100.127.255.254", "fd7a:115c:a1e0::10"].map(|ip| ip.parse().unwrap());
        super::super::class_by_address(arrival, |_| None, &tailnet)
    }

    /// The class on a station that holds a router's passphrase or not.
    fn class_with(arrival: &Arrival, serves_fleet: bool, router: bool) -> CallerClass {
        judged(
            by_address(arrival),
            arrival,
            || serves_fleet,
            || router,
            || false,
        )
    }

    /// The class on a drone that waits to join.
    fn class_joining(arrival: &Arrival) -> CallerClass {
        judged(by_address(arrival), arrival, || false, || false, || true)
    }

    fn class(arrival: &Arrival, serves_fleet: bool) -> CallerClass {
        class_with(arrival, serves_fleet, false)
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

    /// Drones and whoever holds a join file are on the router, so its clients
    /// are no operators once both files are there, and only then.
    #[test]
    fn a_client_of_the_router_is_no_operator() {
        for from in [
            arrival("192.168.50.99", Some("192.168.50.10")),
            arrival("::ffff:192.168.50.99", Some("::ffff:192.168.50.10")),
            arrival("192.168.50.99", None),
            arrival("10.0.0.9", Some("10.0.0.2")),
            arrival("fe80::2", Some("fe80::1")),
        ] {
            assert_eq!(class_with(&from, true, true), CallerClass::FleetHotspot);
            for (serves_fleet, router) in [(true, false), (false, true), (false, false)] {
                assert_eq!(
                    class_with(&from, serves_fleet, router),
                    CallerClass::OperatorLan,
                    "{from:?} {serves_fleet} {router}"
                );
            }
        }
        // The USB address answers on every interface.
        let usb = arrival("192.168.50.99", Some("192.168.7.1"));
        assert_eq!(class_with(&usb, true, true), CallerClass::FleetHotspot);
    }

    /// Whoever claims a drone before it has joined holds the key it registers.
    #[test]
    fn a_drone_that_waits_to_join_trusts_neither_network() {
        for (peer, local) in [
            // On the ground station's hotspot, the station itself included.
            ("192.168.4.33", Some("192.168.4.21")),
            ("192.168.4.1", Some("192.168.4.21")),
            ("192.168.4.33", Some("192.168.7.1")),
            ("169.254.3.4", Some("192.168.4.21")),
            // On the drone's own hotspot.
            ("192.168.4.33", Some("192.168.4.1")),
            ("10.0.0.9", Some("192.168.4.1")),
            // On the router.
            ("192.168.50.99", Some("192.168.50.21")),
            ("::ffff:192.168.50.99", Some("::ffff:192.168.50.21")),
            ("192.168.50.99", Some("192.168.7.1")),
            ("192.168.50.99", None),
            ("fe80::2", Some("fe80::1")),
        ] {
            let from = arrival(peer, local);
            assert_eq!(class_joining(&from), CallerClass::FleetHotspot, "{from:?}");
        }
    }

    /// A program on this computer may use the address the network knows it by.
    #[test]
    fn this_computer_is_no_client_of_the_router() {
        for (peer, local) in [
            ("192.168.50.10", "192.168.50.10"),
            ("::ffff:192.168.50.10", "192.168.50.10"),
            ("fe80::1", "fe80::1"),
        ] {
            let from = arrival(peer, Some(local));
            assert_eq!(class_with(&from, true, true), CallerClass::OperatorLan);
            assert_eq!(class_joining(&from), CallerClass::OperatorLan);
        }
        let on_hotspot = arrival("192.168.4.21", Some("192.168.4.21"));
        assert_eq!(class_joining(&on_hotspot), CallerClass::OperatorLan);
    }

    #[test]
    fn the_box_its_tailnet_and_its_cables_keep_their_trust_beside_a_router() {
        let usb_v6 = Arrival {
            lifeline_link: Some(USB_ADDR),
            ..arrival("fe80::2", Some("fe80::1"))
        };
        for (from, want) in [
            (arrival("127.0.0.1", Some("127.0.0.1")), CallerClass::OnBox),
            (
                arrival("100.64.0.1", Some("100.127.255.254")),
                CallerClass::OperatorLan,
            ),
            (
                arrival("fd7a:115c:a1e0::20", Some("fd7a:115c:a1e0::10")),
                CallerClass::OperatorLan,
            ),
            (
                arrival("192.168.7.42", Some("192.168.7.1")),
                CallerClass::Lifeline,
            ),
            (usb_v6, CallerClass::Lifeline),
            (
                arrival("169.254.3.4", Some("169.254.9.9")),
                CallerClass::Lifeline,
            ),
            // Never trusted, with or without a router.
            (arrival("fd00::9", Some("fd00::1")), CallerClass::Remote),
            (
                arrival("203.0.113.5", Some("192.168.50.10")),
                CallerClass::Remote,
            ),
        ] {
            assert_eq!(class_with(&from, true, true), want, "{from:?}");
            assert_eq!(class_joining(&from), want, "{from:?}");
        }
    }

    #[test]
    fn only_a_file_known_to_be_absent_says_no() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("fleet-station.key");
        assert!(!may_exist(&key));
        std::fs::write(&key, "").unwrap();
        assert!(may_exist(&key));
        // Not a folder, so whether the key is there cannot be told.
        #[cfg(unix)]
        assert!(may_exist(&key.join("inside")));
    }
}
