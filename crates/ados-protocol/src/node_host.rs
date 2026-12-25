//! The browser-facing half of caller trust: whether a request came from a web
//! page that is not on this computer, and whether it addressed this node by one
//! of the node's own names.
//!
//! A web page open in a browser on the node's own computer reaches the node
//! from loopback, so the peer address alone would read it as the local
//! operator. Two headers a page cannot forge tell it apart:
//!
//! - **`Origin`** names the page that sent the request. [`from_another_site`]
//!   accepts only a page served from this computer (`localhost`, `127.0.0.0/8`,
//!   `[::1]`, any port): the on-node cockpit and dashboard, the HDMI kiosk and
//!   the desktop app. `Origin: null` (a sandboxed frame, a `file:` page, a
//!   cross-origin redirect) names nobody and is another site.
//! - **`Sec-Fetch-Site`** is read only when there is no `Origin` (an image, a
//!   navigation). With an `Origin` present it adds nothing and would be wrong:
//!   browsers call `localhost` to `127.0.0.1` cross-site and two ports of
//!   `localhost` same-site, which is exactly how the desktop app and the
//!   cockpit reach the node. A native client sends neither header.
//!
//! DNS rebinding points an attacker's own name at the node, which makes the
//! page same-origin with it. [`host_is_own`] closes that: `Host` must name this
//! node. Browsers always send `Host`, so a request without one is a native
//! client and is accepted; a repeated or malformed one is refused.

use std::net::{IpAddr, Ipv6Addr};

use crate::reach;
use crate::tailnet::{own_tailnet, OwnTailnet};

/// The host part of a `Host` header or an origin.
#[derive(Debug, PartialEq, Eq)]
enum Host {
    /// An address literal, IPv4-mapped IPv6 reduced to IPv4.
    Ip(IpAddr),
    /// A DNS name, lowercase, without a trailing dot.
    Name(String),
}

impl Host {
    /// Parse `host[:port]`, with IPv6 literals in brackets.
    fn parse(authority: &str) -> Option<Host> {
        let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
            let (literal, after) = rest.split_once(']')?;
            let port = match after {
                "" => None,
                _ => Some(after.strip_prefix(':')?),
            };
            let literal = literal.split('%').next().unwrap_or(literal);
            let ip: Ipv6Addr = literal.parse().ok()?;
            (Host::Ip(IpAddr::V6(ip).to_canonical()), port)
        } else {
            let (host, port) = match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            };
            (Self::parse_name_or_v4(host)?, port)
        };
        let port_ok =
            port.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok());
        port_ok.then_some(host)
    }

    fn parse_name_or_v4(host: &str) -> Option<Host> {
        if let Ok(ip) = host.parse() {
            return Some(Host::Ip(IpAddr::V4(ip)));
        }
        let name = host.strip_suffix('.').unwrap_or(host);
        let valid = !name.is_empty()
            && name.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            });
        valid.then(|| Host::Name(name.to_ascii_lowercase()))
    }

    fn is_loopback(&self) -> bool {
        match self {
            Host::Ip(ip) => ip.is_loopback(),
            Host::Name(name) => name == "localhost",
        }
    }
}

/// Whether `origin` is an `http` or `https` page served from this computer.
fn origin_is_loopback(origin: &[u8]) -> bool {
    std::str::from_utf8(origin)
        .ok()
        .and_then(|o| {
            o.strip_prefix("http://")
                .or_else(|| o.strip_prefix("https://"))
        })
        .and_then(Host::parse)
        .is_some_and(|host| host.is_loopback())
}

/// Whether the request was sent by a web page that is not served from this
/// computer. `header` returns a request header by (lowercase) name. See the
/// module docs for the rule.
pub fn from_another_site<'h>(header: impl Fn(&str) -> Option<&'h [u8]>) -> bool {
    match header("origin") {
        Some(origin) => !origin_is_loopback(origin),
        None => header("sec-fetch-site")
            .is_some_and(|site| site == b"cross-site" || site == b"same-site"),
    }
}

/// Whether a request's `Host` headers address this node: a loopback name or
/// address, the address the connection arrived on (`local`), one of the node's
/// tailnet addresses, its hostname, its `.local` name or its tailnet name.
/// `hosts` is every `Host` value the request carries.
///
/// A name that matches nothing cheaper is compared with the name the mDNS
/// responder publishes, whose probe [`reach::mdns_hostname`] caches.
pub fn host_is_own<'h>(hosts: impl IntoIterator<Item = &'h [u8]>, local: Option<IpAddr>) -> bool {
    host_is_own_with(
        hosts,
        local,
        own_tailnet,
        reach::system_hostname,
        reach::mdns_hostname,
    )
}

fn host_is_own_with<'h>(
    hosts: impl IntoIterator<Item = &'h [u8]>,
    local: Option<IpAddr>,
    tailnet: impl FnOnce() -> OwnTailnet,
    hostname: impl FnOnce() -> Option<String>,
    mdns_name: impl FnOnce() -> Option<String>,
) -> bool {
    let mut hosts = hosts.into_iter();
    let Some(raw) = hosts.next() else {
        return true;
    };
    if hosts.next().is_some() {
        return false;
    }
    let Some(host) = std::str::from_utf8(raw).ok().and_then(Host::parse) else {
        return false;
    };
    if host.is_loopback() {
        return true;
    }
    match host {
        Host::Ip(ip) => {
            local.is_some_and(|l| l.to_canonical() == ip)
                || tailnet().addrs.iter().any(|a| a.to_canonical() == ip)
        }
        Host::Name(name) => {
            hostname().is_some_and(|own| {
                is_name_or_label(&name, &own)
                    || name.eq_ignore_ascii_case(&reach::mdns_name_from(&own))
            }) || tailnet()
                .dns_name
                .is_some_and(|own| is_name_or_label(&name, &own))
                || mdns_name().is_some_and(|own| name.eq_ignore_ascii_case(&own))
        }
    }
}

/// Whether `name` is `own` or its first label alone.
fn is_name_or_label(name: &str, own: &str) -> bool {
    name.eq_ignore_ascii_case(own)
        || own
            .split('.')
            .next()
            .is_some_and(|label| name.eq_ignore_ascii_case(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn foreign(headers: &[(&str, &'static str)]) -> bool {
        from_another_site(|name| {
            headers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.as_bytes())
        })
    }

    #[test]
    fn a_page_served_from_this_computer_is_not_another_site() {
        for origin in [
            "http://127.0.0.1:8080",
            "http://localhost:8080",
            "http://localhost:4000",
            "https://localhost",
            "http://[::1]:8080",
        ] {
            assert!(!foreign(&[("origin", origin)]), "{origin}");
        }
    }

    #[test]
    fn any_other_origin_is_another_site() {
        for origin in [
            "https://example.com",
            "http://192.168.1.20:8080",
            "http://localhost.example.com",
            "http://127.0.0.1.example.com",
            "http://localhost@example.com",
            "chrome-extension://localhost",
            "null",
            "",
            "localhost",
        ] {
            assert!(foreign(&[("origin", origin)]), "{origin}");
        }
    }

    #[test]
    fn fetch_metadata_decides_only_without_an_origin() {
        assert!(foreign(&[("sec-fetch-site", "cross-site")]));
        assert!(foreign(&[("sec-fetch-site", "same-site")]));
        assert!(!foreign(&[("sec-fetch-site", "same-origin")]));
        assert!(!foreign(&[("sec-fetch-site", "none")]));
        assert!(!foreign(&[]), "a native client sends neither");
        // The desktop app's page calling the node beside it.
        assert!(!foreign(&[
            ("origin", "http://localhost:4000"),
            ("sec-fetch-site", "cross-site"),
        ]));
        assert!(foreign(&[
            ("origin", "https://example.com"),
            ("sec-fetch-site", "same-origin"),
        ]));
    }

    fn own(hosts: &[&str]) -> bool {
        host_is_own_with(
            hosts.iter().map(|h| h.as_bytes()),
            Some("192.168.1.20".parse().unwrap()),
            || OwnTailnet {
                addrs: vec!["100.64.0.1".parse().unwrap()],
                dns_name: Some("drone-1.example-tailnet.ts.net".into()),
                suffix: Some("example-tailnet.ts.net".into()),
            },
            || Some("skynode".into()),
            || Some("skynode-2.local".into()),
        )
    }

    #[test]
    fn every_own_name_and_address_is_accepted_with_or_without_a_port() {
        for host in [
            "localhost",
            "localhost:8080",
            "LOCALHOST.:8080",
            "127.0.0.1:8080",
            "[::1]",
            "[::1]:8080",
            "[::ffff:127.0.0.1]:8080",
            "192.168.1.20:8080",
            "100.64.0.1",
            "skynode:8080",
            "SkyNode.local:8080",
            "skynode-2.local",
            "drone-1",
            "drone-1.example-tailnet.ts.net",
        ] {
            assert!(own(&[host]), "{host}");
        }
    }

    #[test]
    fn a_name_or_address_that_is_not_this_nodes_is_refused() {
        for host in [
            "example.com",
            "skynode.example.com:8080",
            "other.local",
            "other.example-tailnet.ts.net",
            "192.168.1.21:8080",
            "0.0.0.0:8080",
            "[2001:db8::1]:8080",
        ] {
            assert!(!own(&[host]), "{host}");
        }
    }

    #[test]
    fn a_missing_host_is_a_native_client_and_a_broken_one_is_refused() {
        assert!(own(&[]));
        assert!(!own(&["localhost", "localhost"]), "repeated");
        for host in [
            "",
            ":8080",
            "::1",
            "[::1",
            "[::1]8080",
            "localhost:http",
            "localhost:99999",
            "localhost:80:80",
            "user@localhost",
            "localhost/path",
            "a..b",
        ] {
            assert!(!own(&[host]), "{host:?}");
        }
    }

    /// An IPv6 link-local literal is matched against the address reached.
    #[test]
    fn a_link_local_literal_matches_the_address_reached() {
        let check = |host: &'static str| {
            host_is_own_with(
                [host.as_bytes()],
                Some("fe80::1".parse().unwrap()),
                OwnTailnet::default,
                || None,
                || None,
            )
        };
        assert!(check("[fe80::1]:8080"));
        assert!(!check("[fe80::2]:8080"));
    }
}
