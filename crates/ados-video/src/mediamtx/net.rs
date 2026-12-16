//! LAN address discovery and the TCP readiness probe.

use super::*;
use tokio::net::TcpStream;

/// Discover the SBC's outbound LAN IPv4 by opening a UDP socket toward a public
/// address (no packet is sent — a UDP connect is just a routing-table lookup)
/// and reading the bound local address. mediamtx ICE auto-discovery sometimes
/// only finds 127.0.0.1 on a bench rig, so this is forced into the config as a
/// WebRTC host candidate. Filters loopback + link-local. Best-effort: returns
/// empty on any error.
pub fn detect_lan_ips() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip().to_string();
                if ip != "127.0.0.1" && !ip.starts_with("169.254.") {
                    ips.push(ip);
                }
            }
        }
    }
    ips
}

/// Names of physical wired/WiFi interfaces (`e*`/`en*`/`eth*`/`end*`, `w*`/
/// `wl*`/`wlan*`) plus the Tailscale interface (`tailscale*`), excluding
/// loopback, virtual, container, and mesh interfaces, read from
/// `/sys/class/net`. Used to scope WebRTC ICE host-candidate gathering to real
/// reachable networks so the offer never carries loopback / IPv6 link-local /
/// docker / mesh candidates that just fail their checks. The tailnet address
/// is a host candidate a viewer on the operator's tailnet reaches directly.
/// mediamtx (Pion) re-reads the addresses of these interfaces per WebRTC
/// session, so a node that moves from ethernet to WiFi advertises whichever
/// interface is up. Best-effort: returns empty when `/sys/class/net` is
/// unreadable (mediamtx then falls back to all interfaces).
pub fn physical_lan_interfaces() -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if is_ice_interface(name) {
                    names.push(name.to_string());
                }
            }
        }
    }
    names.sort();
    names
}

/// Whether ICE gathers host candidates on the interface `name`.
fn is_ice_interface(name: &str) -> bool {
    const SKIP: &[&str] = &[
        "lo", "docker", "veth", "br-", "bat", "tap", "tun", "wg", "virbr", "vmnet",
    ];
    if name.starts_with("tailscale") {
        return true;
    }
    if SKIP.iter().any(|p| name.starts_with(p)) {
        return false;
    }
    name.starts_with('e') || name.starts_with('w')
}

/// Async TCP-connect probe: poll `(host, port)` at [`RTSP_BIND_PROBE_INTERVAL`]
/// until a connect succeeds or `timeout` elapses. Each probe uses a short
/// connect timeout so a stalled stack does not hold the loop. Used to gate the
/// encoder spawn on the mediamtx RTSP listener actually accepting.
pub async fn wait_for_tcp_port(host: &str, port: u16, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let connect = TcpStream::connect((host, port));
        let connect_timeout = ados_protocol::loopback_http::CONNECT_TIMEOUT;
        if let Ok(Ok(stream)) = tokio::time::timeout(connect_timeout, connect).await {
            drop(stream);
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(RTSP_BIND_PROBE_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::is_ice_interface;

    #[test]
    fn ice_gathers_on_lan_wifi_and_tailnet_interfaces_only() {
        for yes in ["eth0", "end0", "enp3s0", "wlan0", "wlp2s0", "tailscale0"] {
            assert!(is_ice_interface(yes), "{yes}");
        }
        for no in [
            "lo", "docker0", "veth12", "br-lan", "bat0", "tun0", "wg0", "usb0",
        ] {
            assert!(!is_ice_interface(no), "{no}");
        }
    }
}
