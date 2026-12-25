//! Internet-reachability probing for the uplink router.
//!
//! A successful TCP connect to port 443 of a public anycast resolver
//! ([`HEALTH_ADDRS`]) is treated as a strong proxy for internet reachability
//! over that uplink. No TLS handshake runs, and no name is resolved: the
//! system resolver answers over the active uplink, so while that one is dead a
//! lookup would fail the probe of every healthy alternative too.
//!
//! The probe can be bound to a specific interface via `SO_BINDTODEVICE` so the
//! test exercises that uplink's path, not whatever the kernel default route
//! happens to be at probe time. Binding needs `CAP_NET_RAW`; on `EPERM` (or any
//! non-Linux host where the option does not exist) we fall back to a plain
//! connect on the current default route, which still validates reachability.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tracing::debug;

/// Health-check cadence (the router's tick interval).
pub const HEALTH_INTERVAL: Duration = Duration::from_secs(15);
/// Per-connect timeout.
pub const HEALTH_TIMEOUT: Duration = Duration::from_millis(2500);
/// The probe targets, tried in order: a public anycast resolver's HTTPS port,
/// by address, so the probe measures the uplink and depends on no ADOS service.
/// The IPv6 one answers for an uplink without IPv4 and fails at once on one
/// without IPv6.
pub const HEALTH_ADDRS: [SocketAddr; 3] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), 443),
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1)), 443),
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111)),
        443,
    ),
];

/// Whether one of [`HEALTH_ADDRS`] accepts a TCP connect, optionally bound to
/// `iface`. The blocking connects run on a tokio blocking thread.
pub async fn probe_host(iface: Option<&str>) -> bool {
    let iface = iface.map(|s| s.to_string());
    let probe = move || {
        HEALTH_ADDRS
            .iter()
            .any(|addr| connects(*addr, iface.as_deref()))
    };
    match tokio::task::spawn_blocking(probe).await {
        Ok(ok) => ok,
        Err(exc) => {
            debug!(error = %exc, "uplink.probe_exc");
            false
        }
    }
}

/// Connect to `addr`, bound to `iface` when one is given.
fn connects(addr: SocketAddr, iface: Option<&str>) -> bool {
    let sock = match Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP)) {
        Ok(s) => s,
        Err(exc) => {
            debug!(error = %exc, "uplink.probe_exc");
            return false;
        }
    };

    // SO_BINDTODEVICE: Linux-only and capability-gated. EPERM (or any error)
    // logs at debug and proceeds with a plain connect on the default route.
    if let Some(name) = iface {
        bind_device_best_effort(&sock, name);
    }

    match sock.connect_timeout(&SockAddr::from(addr), HEALTH_TIMEOUT) {
        Ok(()) => true,
        Err(exc) => {
            debug!(iface = iface, %addr, error = %exc, "uplink.connect_failed");
            false
        }
    }
}

#[cfg(any(target_os = "android", target_os = "fuchsia", target_os = "linux"))]
fn bind_device_best_effort(sock: &Socket, iface: &str) {
    if let Err(exc) = sock.bind_device(Some(iface.as_bytes())) {
        debug!(iface = iface, error = %exc, "uplink.bind_iface_failed");
    }
}

#[cfg(not(any(target_os = "android", target_os = "fuchsia", target_os = "linux")))]
fn bind_device_best_effort(_sock: &Socket, iface: &str) {
    // SO_BINDTODEVICE does not exist off Linux; the Python path also degrades
    // to a plain connect here.
    debug!(iface = iface, "uplink.bind_iface_unsupported");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listening_address_is_reachable_and_a_closed_port_is_not() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(connects(addr, None));
        drop(listener);
        assert!(!connects(addr, None));
    }
}
