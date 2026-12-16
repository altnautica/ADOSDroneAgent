//! Tailscale address ranges and this host's own tailnet addresses.
//!
//! A tailnet peer reaches the agent on one of the host's Tailscale addresses,
//! from an address in Tailscale's ranges (`100.64.0.0/10` for IPv4,
//! `fd7a:115c:a1e0::/48` for IPv6). [`is_tailnet_caller`] is the test
//! [`crate::pairing_posture::classify_caller`] applies: both conditions must
//! hold, so a carrier-grade NAT peer on a cellular uplink (the same IPv4 range,
//! but reaching a non-Tailscale local address) is not a tailnet caller.
//!
//! The host's own Tailscale addresses come from the `tailscale-status` sidecar
//! ([`crate::paths::tailscale_status_json`]), which the supervisor rewrites
//! every ten seconds. [`own_tailnet_addrs`] reads it behind a short cache
//! because the transport edges call it once per request.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Tailscale's IPv4 range, `100.64.0.0/10`.
pub const TAILNET_V4_NET: (Ipv4Addr, u8) = (Ipv4Addr::new(100, 64, 0, 0), 10);

/// Tailscale's IPv6 range, `fd7a:115c:a1e0::/48`.
pub const TAILNET_V6_NET: (Ipv6Addr, u8) =
    (Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0), 48);

/// How long [`own_tailnet_addrs`] serves a cached read of the sidecar.
const CACHE_TTL: Duration = Duration::from_secs(5);

/// Whether `ip` is in one of Tailscale's address ranges. An IPv4 address
/// mapped onto IPv6 is tested as the IPv4 address it carries.
pub fn in_tailnet_range(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let (net, bits) = TAILNET_V4_NET;
            let mask = u32::MAX << (32 - bits);
            u32::from(v4) & mask == u32::from(net) & mask
        }
        IpAddr::V6(v6) => {
            let (net, bits) = TAILNET_V6_NET;
            let mask = u128::MAX << (128 - bits);
            u128::from(v6) & mask == u128::from(net) & mask
        }
    }
}

/// Whether a connection from `peer` that arrived on `local` is a tailnet
/// caller: `local` is one of `tailnet_locals` (this host's own Tailscale
/// addresses) and `peer` is in Tailscale's ranges. An unknown local address is
/// never a tailnet caller.
pub fn is_tailnet_caller(peer: IpAddr, local: Option<IpAddr>, tailnet_locals: &[IpAddr]) -> bool {
    let Some(local) = local.map(|l| l.to_canonical()) else {
        return false;
    };
    tailnet_locals.iter().any(|t| t.to_canonical() == local) && in_tailnet_range(peer)
}

/// The Tailscale addresses listed in a `tailscale-status` sidecar at `path`,
/// keeping only addresses in Tailscale's ranges. Empty when the file is absent,
/// unreadable or not the expected shape.
pub fn read_tailnet_addrs(path: &Path) -> Vec<IpAddr> {
    #[derive(serde::Deserialize)]
    struct Ips {
        #[serde(default)]
        ips: Vec<IpAddr>,
    }
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Ips>(&bytes).ok())
        .map(|doc| {
            doc.ips
                .into_iter()
                .filter(|ip| in_tailnet_range(*ip))
                .collect()
        })
        .unwrap_or_default()
}

/// This host's own Tailscale addresses, from the `tailscale-status` sidecar,
/// cached for five seconds. Empty when Tailscale is absent or the sidecar is
/// missing or malformed, which grants no tailnet trust.
pub fn own_tailnet_addrs() -> Vec<IpAddr> {
    static CACHE: Mutex<Option<(Instant, Vec<IpAddr>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((read_at, addrs)) = cache.as_ref() {
        if read_at.elapsed() < CACHE_TTL {
            return addrs.clone();
        }
    }
    let addrs = read_tailnet_addrs(&crate::paths::tailscale_status_json());
    *cache = Some((Instant::now(), addrs.clone()));
    addrs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing_posture::{classify_caller, CallerClass};

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn tailscale_ranges_are_recognised() {
        for inside in [
            "100.64.0.1",
            "100.127.255.254",
            "fd7a:115c:a1e0::10",
            "::ffff:100.64.0.1",
        ] {
            assert!(in_tailnet_range(ip(inside)), "{inside}");
        }
        for outside in [
            "100.63.255.255",
            "100.128.0.1",
            "192.168.1.50",
            "fd7a:115c:a1e1::1",
        ] {
            assert!(!in_tailnet_range(ip(outside)), "{outside}");
        }
    }

    #[test]
    fn a_tailnet_peer_on_the_hosts_tailnet_address_is_operator_lan() {
        let own = [ip("100.64.0.1"), ip("fd7a:115c:a1e0::10")];
        assert_eq!(
            classify_caller(Some(ip("100.127.255.254")), Some(own[0]), |_| false, &own),
            CallerClass::OperatorLan
        );
        assert_eq!(
            classify_caller(
                Some(ip("fd7a:115c:a1e0::20")),
                Some(own[1]),
                |_| false,
                &own
            ),
            CallerClass::OperatorLan
        );
    }

    /// A cellular uplink behind carrier-grade NAT hands out addresses in the
    /// same IPv4 range; reaching a local address that is not the host's own
    /// tailnet address keeps such a peer remote.
    #[test]
    fn a_cgnat_peer_on_a_non_tailnet_local_address_is_remote() {
        let own = [ip("100.64.0.1")];
        assert_eq!(
            classify_caller(
                Some(ip("100.127.255.254")),
                Some(ip("100.100.100.100")),
                |_| false,
                &own
            ),
            CallerClass::Remote
        );
        assert_eq!(
            classify_caller(
                Some(ip("100.127.255.254")),
                Some(ip("100.100.100.100")),
                |_| false,
                &[]
            ),
            CallerClass::Remote
        );
    }

    #[test]
    fn a_forwarded_tailnet_request_is_remote() {
        let own = [ip("100.64.0.1")];
        assert_eq!(
            classify_caller(
                Some(ip("100.127.255.254")),
                Some(own[0]),
                |h| h == "x-forwarded-for",
                &own
            ),
            CallerClass::Remote
        );
    }

    #[test]
    fn a_non_tailnet_peer_on_the_tailnet_address_keeps_its_own_class() {
        let own = [ip("100.64.0.1")];
        assert_eq!(
            classify_caller(Some(ip("203.0.113.7")), Some(own[0]), |_| false, &own),
            CallerClass::Remote
        );
    }

    #[test]
    fn the_sidecar_reader_keeps_only_tailnet_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tailscale.json");
        std::fs::write(
            &path,
            r#"{"schema":1,"ips":["100.64.0.1","fd7a:115c:a1e0::10","192.168.1.50"]}"#,
        )
        .unwrap();
        assert_eq!(
            read_tailnet_addrs(&path),
            vec![ip("100.64.0.1"), ip("fd7a:115c:a1e0::10")]
        );
        std::fs::write(&path, "not json").unwrap();
        assert!(read_tailnet_addrs(&path).is_empty());
        assert!(read_tailnet_addrs(&dir.path().join("absent.json")).is_empty());
    }
}
