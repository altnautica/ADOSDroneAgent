//! What this node is called and where it is reached.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use ados_control_core::paths::FRONT_TCP_PORT;
use ados_control_core::probe::capture;
use serde_json::Value;

use crate::routes::peripherals::modem::Modem;
use crate::routes::setup::detect::host::{Host, Uplink};
use crate::routes::setup::Config;

/// The addresses this node gives itself: its access point and its USB gadget.
pub const HOTSPOT_IP: &str = "192.168.4.1";
pub const USB_GADGET_IP: &str = "192.168.7.1";

const MAVLINK_WS_PORT: i64 = 8765;
/// The router's TCP server, which runs unless the config turns it off.
const MAVLINK_TCP_PORT: i64 = 5760;

const TOOL_TIMEOUT: Duration = Duration::from_millis(1500);

/// The LAN port this front listens on.
pub fn front_port() -> u16 {
    parse_port(std::env::var("ADOS_CONTROL_PORT").ok().as_deref())
}

fn parse_port(raw: Option<&str>) -> u16 {
    raw.and_then(|p| p.trim().parse().ok())
        .filter(|p| *p != 0)
        .unwrap_or(FRONT_TCP_PORT)
}

/// The node's names and IPv4 addresses, loopback excluded.
#[derive(Debug, Clone, Default)]
pub struct Names {
    pub hostname: String,
    /// The `.local` name that resolves; empty when there is none.
    pub mdns: String,
    /// Every address, sorted.
    pub ips: Vec<String>,
    /// The first address of each interface.
    pub by_interface: BTreeMap<String, String>,
}

impl Names {
    /// Read them from the host. Blocking.
    pub fn read() -> Self {
        let mut ips = BTreeSet::new();
        let mut by_interface = BTreeMap::new();
        for (iface, ip) in interface_addresses() {
            ips.insert(ip.clone());
            by_interface.entry(iface).or_insert(ip);
        }
        Self {
            hostname: ados_protocol::reach::system_hostname().unwrap_or_default(),
            mdns: ados_protocol::reach::mdns_hostname().unwrap_or_default(),
            ips: ips.into_iter().collect(),
            by_interface,
        }
    }

    /// The host another machine on the network should dial: the name when it
    /// resolves, else an address, else empty.
    pub fn lan_host(&self) -> String {
        if self.mdns.is_empty() {
            self.ips.first().cloned().unwrap_or_default()
        } else {
            self.mdns.clone()
        }
    }

    /// The `host[:port]` the caller dialled, when it is a name or address this
    /// node answers to, else its loopback one: a forged `Host` never ends up
    /// in an address this node hands out. A proxy's list counts by its first
    /// entry.
    pub fn dialled(&self, header: Option<&str>, port: u16, config: &Config) -> String {
        let first = header.unwrap_or("").split(',').next().unwrap_or("").trim();
        let host = first.split(':').next().unwrap_or("");
        if !host.is_empty() && self.answers_to(host, config) {
            first.to_string()
        } else {
            format!("localhost:{port}")
        }
    }

    fn answers_to(&self, host: &str, config: &Config) -> bool {
        let own = ["localhost", "127.0.0.1", HOTSPOT_IP, USB_GADGET_IP];
        let tunnel = ["setup_url", "api_url"].map(|key| {
            let url = config.text(&format!("/remote_access/cloudflare/{key}"));
            url_host(url)
        });
        own.contains(&host)
            || host == self.mdns
            || (!self.hostname.is_empty()
                && (host == self.hostname || host == format!("{}.local", self.hostname)))
            || self.ips.iter().any(|ip| ip == host)
            || tunnel.contains(&host)
    }
}

/// The host of a URL, without scheme, port and path.
pub fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split('/').next().unwrap_or("");
    host.split(':').next().unwrap_or("")
}

#[cfg(unix)]
fn interface_addresses() -> Vec<(String, String)> {
    nix::ifaddrs::getifaddrs()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let ip = entry.address?.as_sockaddr_in()?.ip();
            (!ip.is_loopback()).then(|| (entry.interface_name, ip.to_string()))
        })
        .collect()
}

#[cfg(not(unix))]
fn interface_addresses() -> Vec<(String, String)> {
    Vec::new()
}

/// The one uplink the connectivity tile names: wired before Wi-Fi before USB
/// before cellular.
pub fn uplink_kind(uplinks: &[Uplink], modem: Option<&Modem>) -> Option<&'static str> {
    let has = |u| uplinks.contains(&u);
    if has(Uplink::Ethernet) {
        Some("ethernet")
    } else if has(Uplink::Wifi) {
        Some("wifi")
    } else if has(Uplink::UsbTether) {
        Some("usb-tether")
    } else if modem.is_some_and(Modem::online) {
        Some("cellular")
    } else {
        None
    }
}

/// The network the Wi-Fi interface is on, if any.
pub async fn wifi_ssid(interfaces: &[String]) -> Option<String> {
    let named = capture("iwgetid", &["-r"], TOOL_TIMEOUT).await;
    let ssid = named.text().trim();
    if !ssid.is_empty() {
        return Some(ssid.to_string());
    }
    for iface in interfaces {
        let link = capture("iw", &["dev", iface, "link"], TOOL_TIMEOUT).await;
        if let Some(ssid) = ssid_in_link(link.text()) {
            return Some(ssid);
        }
    }
    None
}

fn ssid_in_link(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        (key.trim().eq_ignore_ascii_case("ssid") && !value.is_empty()).then(|| value.to_string())
    })
}

/// The Wi-Fi signal in dBm out of `/proc/net/wireless`: that of `iface`, or of
/// the first interface with one. A value no radio reports in dBm is an older
/// driver's own scale, and is not shown.
pub fn wifi_rssi_dbm(host: &Host, iface: Option<&str>) -> Option<i64> {
    let text = std::fs::read_to_string(host.proc.join("net/wireless")).ok()?;
    text.lines().skip(2).find_map(|line| {
        let (name, _) = line.split_once(':')?;
        if iface.is_some_and(|wanted| wanted != name.trim()) {
            return None;
        }
        let level = line.split_whitespace().nth(3)?;
        let dbm: f64 = level.trim_end_matches('.').parse().ok()?;
        (-120.0..=-10.0).contains(&dbm).then_some(dbm as i64)
    })
}

/// The MAVLink WebSocket port of the first one enabled.
pub fn mavlink_ws_port(config: &Config) -> i64 {
    enabled_port(config, &["websocket"], MAVLINK_WS_PORT).unwrap_or(MAVLINK_WS_PORT)
}

/// The MAVLink TCP port, or `None` when every TCP endpoint listed is off.
pub fn mavlink_tcp_port(config: &Config) -> Option<i64> {
    const KINDS: [&str; 2] = ["tcp", "tcp_server"];
    let listed = config
        .list("/mavlink/endpoints")
        .iter()
        .any(|e| is_kind(e, &KINDS));
    if listed {
        enabled_port(config, &KINDS, MAVLINK_TCP_PORT)
    } else {
        Some(MAVLINK_TCP_PORT)
    }
}

fn is_kind(endpoint: &Value, kinds: &[&str]) -> bool {
    endpoint["type"]
        .as_str()
        .is_some_and(|t| kinds.contains(&t))
}

fn enabled_port(config: &Config, kinds: &[&str], default: i64) -> Option<i64> {
    config
        .list("/mavlink/endpoints")
        .iter()
        .find(|e| is_kind(e, kinds) && e["enabled"].as_bool().unwrap_or(true))
        .map(|e| e["port"].as_i64().unwrap_or(default))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::setup::detect::host::tests::{empty, put};

    fn names() -> Names {
        Names {
            hostname: "node".into(),
            mdns: "node.local".into(),
            ips: vec!["10.0.0.5".into()],
            by_interface: BTreeMap::new(),
        }
    }

    #[test]
    fn only_a_host_this_node_answers_to_is_echoed() {
        let config = Config::of(
            "remote_access:\n  cloudflare:\n    setup_url: https://node.example.com/setup\n",
        );
        let dialled = |h: Option<&str>| names().dialled(h, 9090, &config);
        for own in [
            "10.0.0.5:8080",
            "node.local:8080",
            "node",
            "192.168.4.1",
            "192.168.7.1:8080",
            "node.example.com",
        ] {
            assert_eq!(dialled(Some(own)), own);
        }
        for other in [Some("attacker.example.com"), Some(""), Some(","), None] {
            assert_eq!(dialled(other), "localhost:9090", "{other:?}");
        }
        assert_eq!(
            dialled(Some("10.0.0.5:8080, attacker.example.com")),
            "10.0.0.5:8080"
        );
    }

    #[test]
    fn the_front_port_is_the_configured_one_when_it_is_one() {
        assert_eq!(parse_port(Some("9090")), 9090);
        for bad in [None, Some(""), Some("0"), Some("70000"), Some("x")] {
            assert_eq!(parse_port(bad), FRONT_TCP_PORT);
        }
    }

    #[test]
    fn a_node_without_a_name_is_dialled_by_address() {
        let mut names = names();
        assert_eq!(names.lan_host(), "node.local");
        names.mdns.clear();
        assert_eq!(names.lan_host(), "10.0.0.5");
        names.ips.clear();
        assert_eq!(names.lan_host(), "");
    }

    #[test]
    fn the_uplink_shown_is_the_most_wanted_one() {
        use Uplink::{Ethernet, UsbTether, Wifi};
        let modem = crate::routes::peripherals::modem::parse("state: connected\n");
        let kind = |up: &[Uplink]| uplink_kind(up, Some(&modem));
        assert_eq!(kind(&[Ethernet, UsbTether, Wifi]), Some("ethernet"));
        assert_eq!(kind(&[UsbTether, Wifi]), Some("wifi"));
        assert_eq!(kind(&[UsbTether]), Some("usb-tether"));
        assert_eq!(kind(&[]), Some("cellular"));
        assert_eq!(uplink_kind(&[], None), None);
    }

    #[test]
    fn wifi_signal_and_name_are_read_from_the_tools() {
        let (_dir, host) = empty();
        let table = |level: &str| {
            let text = format!("h1\nh2\nwlan0: 0000   54.  {level}  -256  0 0 0 0 0 0\n");
            put(host.proc.join("net/wireless"), &text);
            wifi_rssi_dbm(&host, None)
        };
        assert_eq!(table("-56."), Some(-56));
        assert_eq!(table("54."), None);
        table("-56.");
        assert_eq!(wifi_rssi_dbm(&host, Some("wlan0")), Some(-56));
        assert_eq!(wifi_rssi_dbm(&host, Some("wlan1")), None);
        let link = "Connected to 00:11:22:33:44:55\n\tSSID: Field Net\n\tfreq: 5180\n";
        assert_eq!(ssid_in_link(link).as_deref(), Some("Field Net"));
        assert_eq!(ssid_in_link("Not connected.\n"), None);
    }

    #[test]
    fn mavlink_ports_follow_the_endpoints() {
        let ports = |yaml: &str| {
            let config = Config::of(yaml);
            (mavlink_ws_port(&config), mavlink_tcp_port(&config))
        };
        assert_eq!(ports(""), (8765, Some(5760)));
        let moved = "mavlink:\n  endpoints:\n\
            \x20 - {type: websocket, port: 9001, enabled: true}\n\
            \x20 - {type: tcp, port: 5999, enabled: true}\n";
        assert_eq!(ports(moved), (9001, Some(5999)));
        let off = "mavlink:\n  endpoints:\n  - {type: tcp, port: 5999, enabled: false}\n";
        assert_eq!(ports(off), (8765, None));
    }
}
