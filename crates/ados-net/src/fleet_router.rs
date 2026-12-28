//! Where this ground station stands on the operator's Wi-Fi router.
//!
//! The router runs its own network and hands out the addresses; the ground
//! station is an ordinary client on a wired port. [`Surroundings::station`] finds
//! that port and the address on it, and says in words for the operator why there
//! is none. Drones judge an address by its /24, so the router's network has to be
//! one. [`current`] is what every service asks: the router the fleet uses now.

use std::net::Ipv4Addr;
use std::path::Path;

use ados_config::fleet_router::{fleet_router_settings, FleetRouterSettings};
use ados_protocol::fleet_join::FLEET_ROUTER_PSK_FILE;

/// The router the fleet uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetRouter {
    pub ssid: String,
    /// This station's end of it, or why drones cannot use it, for the operator.
    pub station: Result<RouterStation, String>,
}

/// This station's end of the cable to the router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterStation {
    pub iface: String,
    pub addr: Ipv4Addr,
}

/// One wired port of this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiredPort {
    pub name: String,
    /// Lowercase.
    pub mac: String,
    /// Whether a cable with something at its other end is plugged in.
    pub carrier: bool,
    /// The private IPv4 addresses on it and the mask of each.
    pub addrs: Vec<(Ipv4Addr, Ipv4Addr)>,
}

impl WiredPort {
    /// The address the router gave it, while the cable is in. One that can be
    /// used comes before one that cannot.
    fn addr(&self) -> Option<(Ipv4Addr, Ipv4Addr)> {
        let usable = |(addr, mask): &&(Ipv4Addr, Ipv4Addr)| fault(*addr, *mask).is_none();
        let addrs = self.addrs.iter().filter(|_| self.carrier);
        addrs.clone().find(usable).or(addrs.clone().next()).copied()
    }
}

/// What an operator is told while the router has no name or no passphrase.
pub const NOT_SET_UP: &str = "The router is not set up. Enter its Wi-Fi name and passphrase first.";
const NOT_SHARED: &str = "This computer answers only itself, so no drone can register. Switch the router off and on again to open it to the network.";
const NO_PORT: &str = "No wired port has an address from the router. Check the cable between the router and this computer.";
const SEVERAL_PORTS: &str = "Several wired ports are connected. Choose the one the router is on.";
const NOT_A_24: &str = "The router's network has to use the mask 255.255.255.0.";
const OWN_NETWORK: &str = "The router uses addresses this ground station needs for itself (192.168.4.x and 192.168.7.x). Give the router another network.";

/// The mask of a /24.
const MASK_24: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);

/// Why drones could not reach this station at `addr`.
fn fault(addr: Ipv4Addr, mask: Ipv4Addr) -> Option<&'static str> {
    if mask != MASK_24 {
        Some(NOT_A_24)
    } else if matches!(addr.octets(), [192, 168, 4 | 7, _]) {
        Some(OWN_NETWORK)
    } else {
        None
    }
}

/// The router the fleet uses now, read from the config and the ports. `None`
/// while it is switched off. Reads files, so an async caller runs it off the
/// reactor.
pub fn current() -> Option<FleetRouter> {
    let settings = fleet_router_settings()
        .inspect_err(|error| tracing::debug!(%error, "fleet_router_settings_unreadable"))
        .ok()?;
    settings.enabled.then(|| FleetRouter {
        station: Surroundings {
            passphrase: passphrase_at(Path::new(FLEET_ROUTER_PSK_FILE)).is_some(),
            shared: ados_config::reachable_on_lan_now(),
            ports: &wired_ports(),
        }
        .station(&settings),
        ssid: settings.ssid,
    })
}

/// What decides beside the settings whether drones can use the router.
#[derive(Debug, Clone, Copy)]
pub struct Surroundings<'a> {
    /// Whether the router's passphrase is kept.
    pub passphrase: bool,
    /// Whether this computer answers others on the network.
    pub shared: bool,
    pub ports: &'a [WiredPort],
}

impl Surroundings<'_> {
    /// The port and address the router is reached on, as `settings` name it. The
    /// error is for the operator.
    pub fn station(&self, settings: &FleetRouterSettings) -> Result<RouterStation, String> {
        let found = if settings.ssid.is_empty() || !self.passphrase {
            Err(NOT_SET_UP)
        } else if !self.shared {
            Err(NOT_SHARED)
        } else {
            choose(self.ports, &settings.interface)
        };
        found.map_err(str::to_string)
    }
}

/// The router's passphrase as it is kept at `path`.
pub fn passphrase_at(path: &Path) -> Option<String> {
    let kept = std::fs::read_to_string(path).ok()?;
    let kept = kept.trim_end_matches(['\r', '\n']);
    (!kept.is_empty()).then(|| kept.to_string())
}

/// The router's port among `ports`; `mac` is empty or names the only one that counts.
fn choose(ports: &[WiredPort], mac: &str) -> Result<RouterStation, &'static str> {
    let wanted = |port: &&WiredPort| mac.is_empty() || port.mac.eq_ignore_ascii_case(mac);
    let mut connected = ports
        .iter()
        .filter(wanted)
        .filter_map(|port| Some((port, port.addr()?)));
    let (port, (addr, mask)) = connected.next().ok_or(NO_PORT)?;
    if connected.next().is_some() {
        return Err(SEVERAL_PORTS);
    }
    match fault(addr, mask) {
        Some(why) => Err(why),
        None => Ok(RouterStation {
            iface: port.name.clone(),
            addr,
        }),
    }
}

/// Every wired port of this computer, by name.
pub fn wired_ports() -> Vec<WiredPort> {
    let read = |iface: &str, file: &str| {
        std::fs::read_to_string(format!("/sys/class/net/{iface}/{file}"))
            .map(|text| text.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let addrs = private_addrs();
    ados_protocol::netif::list_wired()
        .into_iter()
        .map(|name| WiredPort {
            mac: read(&name, "address"),
            carrier: read(&name, "carrier") == "1",
            addrs: addrs
                .iter()
                .filter(|(iface, ..)| *iface == name)
                .map(|(_, addr, mask)| (*addr, *mask))
                .collect(),
            name,
        })
        .collect()
}

/// The private IPv4 addresses of this computer: interface, address and mask.
#[cfg(unix)]
fn private_addrs() -> Vec<(String, Ipv4Addr, Ipv4Addr)> {
    nix::ifaddrs::getifaddrs()
        .into_iter()
        .flatten()
        .filter_map(|ifa| {
            let addr = ifa.address?.as_sockaddr_in()?.ip();
            let mask = ifa.netmask?.as_sockaddr_in()?.ip();
            addr.is_private()
                .then_some((ifa.interface_name, addr, mask))
        })
        .collect()
}

#[cfg(not(unix))]
fn private_addrs() -> Vec<(String, Ipv4Addr, Ipv4Addr)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(name: &str, mac: &str, addrs: &[[u8; 4]]) -> WiredPort {
        WiredPort {
            name: name.into(),
            mac: mac.into(),
            carrier: true,
            addrs: addrs
                .iter()
                .map(|a| (Ipv4Addr::from(*a), MASK_24))
                .collect(),
        }
    }

    const A: &str = "02:00:00:00:00:0a";
    const B: &str = "02:00:00:00:00:0b";

    #[test]
    fn the_only_connected_port_is_the_routers() {
        let ports = [
            port("eno1", A, &[]),
            port("enp2s0", B, &[[192, 168, 50, 10]]),
        ];
        let found = choose(&ports, "").unwrap();
        assert_eq!(found.iface, "enp2s0");
        assert_eq!(found.addr, Ipv4Addr::new(192, 168, 50, 10));
    }

    #[test]
    fn a_port_without_a_cable_or_an_address_is_no_port() {
        let unplugged = WiredPort {
            carrier: false,
            ..port("eno1", A, &[[192, 168, 50, 10]])
        };
        assert_eq!(choose(&[unplugged], ""), Err(NO_PORT));
        assert_eq!(choose(&[port("eno1", A, &[])], ""), Err(NO_PORT));
        assert_eq!(choose(&[], ""), Err(NO_PORT));
    }

    #[test]
    fn several_ports_need_a_choice_and_the_choice_is_the_only_one_looked_at() {
        let ports = [
            port("eno1", A, &[[10, 0, 0, 5]]),
            port("enp2s0", B, &[[192, 168, 50, 10]]),
        ];
        assert_eq!(choose(&ports, ""), Err(SEVERAL_PORTS));
        assert_eq!(
            choose(&ports, &B.to_uppercase()).unwrap().iface,
            "enp2s0",
            "a MAC address is the same in capitals"
        );
        assert_eq!(choose(&ports[..1], B), Err(NO_PORT));
    }

    #[test]
    fn a_network_drones_could_not_use_is_named() {
        let mut wide = port("eno1", A, &[[10, 0, 0, 5]]);
        wide.addrs[0].1 = Ipv4Addr::new(255, 255, 0, 0);
        assert_eq!(choose(&[wide], ""), Err(NOT_A_24));
        for third in [4, 7] {
            let own = port("eno1", A, &[[192, 168, third, 9]]);
            assert_eq!(choose(&[own], ""), Err(OWN_NETWORK));
        }
    }

    #[test]
    fn a_router_drones_could_not_use_says_why() {
        let ready = Surroundings {
            passphrase: true,
            shared: true,
            ports: &[port("eno1", A, &[[192, 168, 50, 10]])],
        };
        let named = FleetRouterSettings {
            enabled: true,
            ssid: "Field".into(),
            interface: String::new(),
        };
        assert!(ready.station(&named).is_ok());
        let keyless = Surroundings {
            passphrase: false,
            ..ready
        };
        assert_eq!(keyless.station(&named), Err(NOT_SET_UP.into()));
        let unnamed = FleetRouterSettings::default();
        assert_eq!(ready.station(&unnamed), Err(NOT_SET_UP.into()));
        let closed = Surroundings {
            shared: false,
            ..ready
        };
        assert_eq!(closed.station(&named), Err(NOT_SHARED.into()));
    }

    #[test]
    fn a_usable_address_wins_over_another_on_the_same_port() {
        let both = port("eno1", A, &[[192, 168, 4, 9], [192, 168, 50, 10]]);
        let found = choose(&[both], "").unwrap();
        assert_eq!(found.addr, Ipv4Addr::new(192, 168, 50, 10));
    }
}
