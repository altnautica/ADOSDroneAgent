//! Tailscale address ranges and this host's own tailnet identity.
//!
//! A tailnet peer reaches the agent on one of the host's Tailscale addresses,
//! from an address in Tailscale's ranges (`100.64.0.0/10` for IPv4,
//! `fd7a:115c:a1e0::/48` for IPv6). [`is_tailnet_caller`] is the test
//! [`crate::pairing_posture::classify_caller`] applies: both conditions must
//! hold, so a carrier-grade NAT peer on a cellular uplink (the same IPv4 range,
//! but reaching a non-Tailscale local address) is not a tailnet caller.
//!
//! The host's own Tailscale addresses, name and tailnet come from the
//! `tailscale-status` sidecar ([`crate::paths::tailscale_status_json`]), which
//! the supervisor rewrites every ten seconds. [`own_tailnet`] reads it behind a
//! short cache because the transport edges call it once per request.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Tailscale's IPv4 range, `100.64.0.0/10`.
pub const TAILNET_V4_NET: (Ipv4Addr, u8) = (Ipv4Addr::new(100, 64, 0, 0), 10);

/// Tailscale's IPv6 range, `fd7a:115c:a1e0::/48`.
pub const TAILNET_V6_NET: (Ipv6Addr, u8) =
    (Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0), 48);

/// How long [`own_tailnet`] serves a cached read of the sidecar.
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

/// This host's identity on its tailnet. Empty when Tailscale is absent, which
/// grants no tailnet trust.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnTailnet {
    /// The host's Tailscale addresses, only those in Tailscale's ranges.
    pub addrs: Vec<IpAddr>,
    /// The host's MagicDNS name, `<node>.<tailnet suffix>`, lowercase.
    pub dns_name: Option<String>,
    /// The tailnet's MagicDNS suffix, lowercase.
    pub suffix: Option<String>,
}

impl OwnTailnet {
    /// Whether `origin` is an HTTPS page on a name in this host's own tailnet:
    /// `https://`, one or more lowercase DNS labels, the tailnet suffix, then an
    /// optional port. Anyone can publish a page on a tailnet name of their own,
    /// so a name in any other tailnet is not enough.
    pub fn owns_origin(&self, origin: &str) -> bool {
        let (Some(suffix), Some(rest)) = (&self.suffix, origin.strip_prefix("https://")) else {
            return false;
        };
        let host = match rest.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                host
            }
            _ => rest,
        };
        let Some(name) = host
            .strip_suffix(suffix.as_str())
            .and_then(|n| n.strip_suffix('.'))
        else {
            return false;
        };
        name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
    }
}

/// This host's tailnet identity from a `tailscale-status` sidecar at `path`.
/// Empty when the file is absent, unreadable or not the expected shape.
pub fn read_own_tailnet(path: &Path) -> OwnTailnet {
    #[derive(serde::Deserialize)]
    struct Doc {
        #[serde(default)]
        ips: Vec<IpAddr>,
        #[serde(default)]
        dns_name: Option<String>,
        #[serde(default)]
        tailnet: Option<String>,
    }
    let Some(doc) = crate::sidecar::read_fresh_from::<Doc>(
        path,
        "tailscale-status",
        std::time::SystemTime::now(),
    )
    .fresh() else {
        return OwnTailnet::default();
    };
    let name = |raw: Option<String>| {
        raw.map(|n| n.trim_matches('.').to_ascii_lowercase())
            .filter(|n| !n.is_empty())
    };
    OwnTailnet {
        addrs: doc
            .ips
            .into_iter()
            .filter(|ip| in_tailnet_range(*ip))
            .collect(),
        dns_name: name(doc.dns_name),
        suffix: name(doc.tailnet),
    }
}

/// This host's own tailnet identity, from the `tailscale-status` sidecar,
/// cached for five seconds.
pub fn own_tailnet() -> OwnTailnet {
    static CACHE: Mutex<Option<(Instant, OwnTailnet)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((read_at, own)) = cache.as_ref() {
        if read_at.elapsed() < CACHE_TTL {
            return own.clone();
        }
    }
    let own = read_own_tailnet(&crate::paths::tailscale_status_json());
    *cache = Some((Instant::now(), own.clone()));
    own
}

/// This host's own Tailscale addresses (see [`own_tailnet`]).
pub fn own_tailnet_addrs() -> Vec<IpAddr> {
    own_tailnet().addrs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing_posture::{classify_caller, Arrival, CallerClass};

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn class(peer: &str, local: &str, own: &[IpAddr]) -> CallerClass {
        let arrival = Arrival {
            peer: Some(ip(peer)),
            local: Some(ip(local)),
            on_lifeline_link: false,
        };
        classify_caller(&arrival, |_| None, own)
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
            class("100.127.255.254", "100.64.0.1", &own),
            CallerClass::OperatorLan
        );
        assert_eq!(
            class("fd7a:115c:a1e0::20", "fd7a:115c:a1e0::10", &own),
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
            class("100.127.255.254", "100.100.100.100", &own),
            CallerClass::Remote
        );
        assert_eq!(
            class("100.127.255.254", "100.100.100.100", &[]),
            CallerClass::Remote
        );
    }

    #[test]
    fn a_forwarded_tailnet_request_is_remote() {
        let own = [ip("100.64.0.1")];
        let arrival = Arrival {
            peer: Some(ip("100.127.255.254")),
            local: Some(own[0]),
            on_lifeline_link: false,
        };
        let forwarded = |h: &str| (h == "x-forwarded-for").then_some(&b"203.0.113.7"[..]);
        assert_eq!(
            classify_caller(&arrival, forwarded, &own),
            CallerClass::Remote
        );
    }

    #[test]
    fn a_non_tailnet_peer_on_the_tailnet_address_keeps_its_own_class() {
        let own = [ip("100.64.0.1")];
        assert_eq!(
            class("203.0.113.7", "100.64.0.1", &own),
            CallerClass::Remote
        );
    }

    #[test]
    fn the_sidecar_reader_keeps_the_nodes_name_and_only_tailnet_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tailscale.json");
        std::fs::write(
            &path,
            r#"{"schema":1,"ips":["100.64.0.1","fd7a:115c:a1e0::10","192.168.1.50"],
                "dns_name":"Drone-1.example-tailnet.ts.net.","tailnet":"example-tailnet.ts.net"}"#,
        )
        .unwrap();
        assert_eq!(
            read_own_tailnet(&path),
            OwnTailnet {
                addrs: vec![ip("100.64.0.1"), ip("fd7a:115c:a1e0::10")],
                dns_name: Some("drone-1.example-tailnet.ts.net".into()),
                suffix: Some("example-tailnet.ts.net".into()),
            }
        );
        // A node that is logged out names no tailnet.
        std::fs::write(&path, r#"{"ips":[],"dns_name":null,"tailnet":null}"#).unwrap();
        assert_eq!(read_own_tailnet(&path), OwnTailnet::default());
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_own_tailnet(&path), OwnTailnet::default());
        assert_eq!(
            read_own_tailnet(&dir.path().join("absent.json")),
            OwnTailnet::default()
        );
    }

    #[test]
    fn only_https_origins_in_the_nodes_own_tailnet_are_its_own() {
        let own = OwnTailnet {
            suffix: Some("example-tailnet.ts.net".into()),
            ..OwnTailnet::default()
        };
        for ok in [
            "https://drone-1.example-tailnet.ts.net",
            "https://gcs.example-tailnet.ts.net:8443",
        ] {
            assert!(own.owns_origin(ok), "{ok}");
            assert!(!OwnTailnet::default().owns_origin(ok), "no tailnet: {ok}");
        }
        for bad in [
            "https://gcs.other-tailnet.ts.net",
            "https://gcs.not-example-tailnet.ts.net",
            "http://drone-1.example-tailnet.ts.net",
            "https://example-tailnet.ts.net",
            "https://.example-tailnet.ts.net",
            "https://drone-1.example-tailnet.ts.net.example.com",
            "https://example.com",
            "https://drone_1.example-tailnet.ts.net",
            "https://drone-1.example-tailnet.ts.net/path",
            "https://drone-1..example-tailnet.ts.net",
        ] {
            assert!(!own.owns_origin(bad), "{bad}");
        }
    }
}
