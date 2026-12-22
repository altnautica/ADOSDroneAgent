//! The `network` section: the primary IPv4 and the wired and Wi-Fi MACs.

use std::path::Path;

use ados_control_core::probe;
use ados_protocol::{netif, tailnet};

use super::DiagnosticsNetwork;
use crate::routes::reachable_addr::{default_route_iface, preferred_addr, LocalAddr};

const NET_DIR: &str = "/sys/class/net";
const ROUTE_TABLE: &str = "/proc/net/route";

/// The network block. The interfaces are found by what they are, since their
/// names vary across boards (`eth0`, `end0`, `enp1s0`), and the flight radio is
/// never reported as the Wi-Fi. Each leg is `null` when nothing answers it.
pub(super) async fn collect_network() -> DiagnosticsNetwork {
    let listed = probe::capture("ip", &["-4", "-o", "addr", "show"], probe::PROBE_TIMEOUT).await;
    let addrs = parse_addrs(listed.text());
    probe::offload(move || {
        let route = std::fs::read_to_string(ROUTE_TABLE).unwrap_or_default();
        let (mac_wired, mac_wifi) = nic_macs(Path::new(NET_DIR));
        DiagnosticsNetwork {
            ip: primary_ipv4(&addrs, &route),
            mac_wired,
            mac_wifi,
        }
    })
    .await
    .unwrap_or(DiagnosticsNetwork {
        ip: None,
        mac_wired: None,
        mac_wifi: None,
    })
}

/// The MACs of the first wired port and the first Wi-Fi adapter that is not a
/// flight radio, by interface name.
fn nic_macs(net: &Path) -> (Option<String>, Option<String>) {
    let mac = |iface: &str| {
        let mac = std::fs::read_to_string(net.join(iface).join("address")).ok()?;
        let mac = mac.trim();
        (!mac.is_empty()).then(|| mac.to_string())
    };
    let wired = netif::list_wired_in(net).iter().find_map(|n| mac(n));
    let wifi = netif::list_wireless_in(net)
        .iter()
        .filter(|w| !netif::is_wfb_adapter(&w.driver, netif::usb_vid_pid_in(net, &w.name)))
        .find_map(|w| mac(&w.name));
    (wired, wifi)
}

/// The address an operator on the local network reaches the node at: the one on
/// the default route's interface, else the first the node holds. A tailnet
/// address is reported only when there is no other.
fn primary_ipv4(addrs: &[LocalAddr], route: &str) -> Option<String> {
    let iface = default_route_iface(route).unwrap_or_default();
    let on_tailnet = |a: &&LocalAddr| a.addr.parse().is_ok_and(tailnet::in_tailnet_range);
    let local: Vec<LocalAddr> = addrs.iter().filter(|a| !on_tailnet(a)).cloned().collect();
    preferred_addr(&local, &iface).or_else(|| preferred_addr(addrs, &iface))
}

/// The non-loopback addresses in `ip -4 -o addr show` output:
/// `2: end0    inet 192.168.1.42/24 brd … scope global end0`.
fn parse_addrs(text: &str) -> Vec<LocalAddr> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let iface = fields.nth(1)?;
            let cidr = fields.skip_while(|f| *f != "inet").nth(1)?;
            let (addr, prefix) = cidr.split_once('/').unwrap_or((cidr, "32"));
            let ip: std::net::Ipv4Addr = addr.parse().ok()?;
            (!ip.is_loopback()).then(|| LocalAddr {
                iface: iface.to_string(),
                addr: addr.to_string(),
                prefix: prefix.parse().unwrap_or(32),
            })
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const ADDRS: &str = "\
1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever
3: tailscale0    inet 100.100.1.2/32 scope global tailscale0\\       valid_lft forever
4: wlan1    inet 192.168.4.1/24 brd 192.168.4.255 scope global wlan1\\       valid_lft forever
2: end0    inet 192.168.1.42/24 brd 192.168.1.255 scope global dynamic end0\\       valid_lft 86s
";
    const ROUTE: &str = "\
Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT
end0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
";

    #[test]
    fn the_primary_address_is_the_default_routes_never_the_tailnets() {
        let addrs = parse_addrs(ADDRS);
        assert_eq!(addrs.len(), 3, "loopback is not listed: {addrs:?}");
        assert_eq!(primary_ipv4(&addrs, ROUTE).as_deref(), Some("192.168.1.42"));
        // No default route (a node on its own hotspot): the local address.
        assert_eq!(primary_ipv4(&addrs, "").as_deref(), Some("192.168.4.1"));
        // Only the tailnet is left.
        assert_eq!(
            primary_ipv4(&addrs[..1], ROUTE).as_deref(),
            Some("100.100.1.2")
        );
        assert_eq!(primary_ipv4(&[], ROUTE), None);
    }

    /// One netdev under a fake `/sys/class/net`, bound to `driver`.
    fn netdev(net: &Path, name: &str, driver: &str, wireless: bool, mac: &str) {
        let dir = net.join(name);
        let device = net.join(format!("devices-{name}"));
        let drv = net.join("drivers").join(driver);
        std::fs::create_dir_all(&drv).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&drv, device.join("driver")).unwrap();
        std::os::unix::fs::symlink(&device, dir.join("device")).unwrap();
        std::fs::write(dir.join("type"), "1\n").unwrap();
        std::fs::write(dir.join("address"), format!("{mac}\n")).unwrap();
        if wireless {
            std::fs::create_dir(dir.join("phy80211")).unwrap();
        }
    }

    #[test]
    fn the_macs_are_found_by_device_and_the_flight_radio_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let net = dir.path();
        netdev(net, "end0", "st_gmac", false, "02:00:00:00:00:01");
        netdev(net, "wlan0", "rtl88x2eu", true, "02:00:00:00:00:02");
        netdev(net, "wlan1", "brcmfmac", true, "02:00:00:00:00:03");
        assert_eq!(
            nic_macs(net),
            (
                Some("02:00:00:00:00:01".to_string()),
                Some("02:00:00:00:00:03".to_string())
            )
        );
    }
}
