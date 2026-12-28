use super::*;
use std::io::Write;
use std::path::PathBuf;

/// Classify a peer that reached this host on an ordinary LAN address.
fn class(ip: &str) -> CallerClass {
    class_on(ip, Some("192.168.1.20"))
}

fn arrival(ip: &str, local: Option<&str>) -> Arrival {
    Arrival {
        peer: Some(ip.parse().unwrap()),
        local: local.map(|l| l.parse().unwrap()),
        lifeline_link: None,
    }
}

fn class_on(ip: &str, local: Option<&str>) -> CallerClass {
    classify_caller(&arrival(ip, local), |_| None, &[])
}

/// Classify a loopback request carrying one header.
fn loopback_with(name: &str, value: &'static str) -> CallerClass {
    classify_caller(
        &arrival("127.0.0.1", Some("127.0.0.1")),
        |h| (h == name).then_some(value.as_bytes()),
        &[],
    )
}

/// The local operator: a loopback peer with no relay header.
#[test]
fn a_loopback_peer_with_no_forwarding_header_is_on_box() {
    for ip in ["127.0.0.1", "127.0.0.53", "::1", "::ffff:127.0.0.1"] {
        assert_eq!(class(ip), CallerClass::OnBox, "{ip}");
    }
}

/// A tunnel terminating on this host (a tunnel's ingress to localhost)
/// delivers every internet request from 127.0.0.1 with one of these headers
/// set. Reading that caller as on-box, as a lifeline or as a PIN claimant is
/// the exposure this classification exists to close.
#[test]
fn a_loopback_peer_carrying_any_forwarding_header_is_remote() {
    for header in FORWARDED_HEADERS {
        assert_eq!(
            loopback_with(header, "203.0.113.5"),
            CallerClass::Remote,
            "loopback + {header} is a relayed caller"
        );
    }
}

/// A website open in a browser on this computer reaches the node from loopback;
/// the on-node cockpit does too, and only the page's origin tells them apart.
#[test]
fn a_loopback_request_from_another_site_is_remote() {
    for (name, value, want) in [
        ("origin", "https://example.com", CallerClass::Remote),
        ("origin", "null", CallerClass::Remote),
        ("sec-fetch-site", "cross-site", CallerClass::Remote),
        ("sec-fetch-site", "same-site", CallerClass::Remote),
        ("sec-fetch-site", "same-origin", CallerClass::OnBox),
        ("origin", "http://127.0.0.1:8080", CallerClass::OnBox),
        ("origin", "http://localhost:4000", CallerClass::OnBox),
        ("origin", "http://[::1]:8080", CallerClass::OnBox),
    ] {
        assert_eq!(loopback_with(name, value), want, "{name}: {value}");
    }
}

/// The page rule is about loopback trust only: a LAN browser running Mission
/// Control from another host keeps its own class.
#[test]
fn an_origin_does_not_change_an_off_box_peers_class() {
    let origin = |h: &str| (h == "origin").then_some(&b"http://192.168.4.20:4000"[..]);
    assert_eq!(
        classify_caller(&arrival("192.168.4.20", Some("192.168.4.1")), origin, &[]),
        CallerClass::Lifeline
    );
    assert_eq!(
        classify_caller(&arrival("192.168.1.50", Some("192.168.1.20")), origin, &[]),
        CallerClass::OperatorLan
    );
}

/// A reverse proxy elsewhere on the LAN is no more trustworthy than one on
/// this host: once a request was forwarded, its socket address no longer
/// says where it came from.
#[test]
fn a_forwarded_request_is_remote_from_any_peer() {
    for ip in ["192.168.4.20", "192.168.1.50", "169.254.3.4", "fe80::1"] {
        assert_eq!(
            classify_caller(
                &arrival(ip, Some("192.168.4.1")),
                |h| (h == "x-forwarded-for").then_some(&b"203.0.113.5"[..]),
                &[]
            ),
            CallerClass::Remote,
            "{ip} + x-forwarded-for"
        );
    }
}

#[test]
fn an_unknown_peer_is_remote() {
    assert_eq!(
        classify_caller(&Arrival::default(), |_| None, &[]),
        CallerClass::Remote
    );
}

/// The lifelines a headless unpaired unit is actually reached from. These
/// are the reason this is a caller filter and not a narrowed bind: a literal
/// loopback+link-local bind would remove the AP and USB paths and leave a
/// fresh device unreachable to its own operator.
#[test]
fn the_first_boot_lifelines_classify_as_lifelines() {
    for (ip, local) in [
        // A phone joined to the hotspot, reaching the AP address.
        ("192.168.4.37", Some("192.168.4.1")),
        // A laptop on the USB gadget net.
        ("192.168.7.42", Some("192.168.7.1")),
        // IPv4 link-local needs no particular local address.
        ("169.254.11.9", None),
        // An IPv4 lifeline mapped onto v6, on a v6 listener.
        ("::ffff:192.168.4.20", Some("::ffff:192.168.4.1")),
    ] {
        assert_eq!(class_on(ip, local), CallerClass::Lifeline, "{ip}");
    }
}

/// Every interface answers on `fe80::/10`, so an IPv6 link-local peer is a
/// lifeline only on the hotspot or USB interface; elsewhere it is a LAN host.
#[test]
fn an_ipv6_link_local_peer_is_a_lifeline_only_on_a_lifeline_interface() {
    let lan = arrival("fe80::2", Some("fe80::1"));
    assert_eq!(
        classify_caller(&lan, |_| None, &[]),
        CallerClass::OperatorLan
    );
    let hotspot = Arrival {
        lifeline_link: Some(HOTSPOT_ADDR),
        ..lan
    };
    assert_eq!(
        classify_caller(&hotspot, |_| None, &[]),
        CallerClass::Lifeline
    );
}

#[test]
fn the_lifeline_interface_is_the_one_carrying_its_address() {
    let v4 = |s: &str| s.parse::<std::net::Ipv4Addr>().unwrap();
    let addrs = [
        (2, v4("192.168.1.20")),
        (3, v4("192.168.4.1")),
        (4, v4("192.168.7.1")),
    ];
    assert_eq!(lifeline_addr_on(2, addrs), None);
    assert_eq!(lifeline_addr_on(3, addrs), Some(HOTSPOT_ADDR));
    assert_eq!(lifeline_addr_on(4, addrs), Some(v4("192.168.7.1")));
    assert_eq!(lifeline_addr_on(5, addrs), None);
}

/// The scope id comes from the socket; without one, or on an interface that is
/// not a lifeline, the peer gets no lifeline trust.
#[test]
fn an_unscoped_or_unknown_link_local_arrival_is_not_on_a_lifeline() {
    for scope in [0, u32::MAX] {
        let peer = SocketAddr::V6(std::net::SocketAddrV6::new(
            "fe80::2".parse().unwrap(),
            40000,
            0,
            scope,
        ));
        assert_eq!(
            Arrival::new(peer, None).lifeline_link,
            None,
            "scope {scope}"
        );
    }
}

/// The interface read sees the loopback address every host has.
#[test]
#[cfg(unix)]
fn the_interface_read_lists_loopback() {
    assert!(interface_v4_addrs()
        .iter()
        .any(|(index, addr)| *index != 0 && addr.is_loopback()));
}

/// A home or office LAN numbered like the AP subnet is the operator LAN,
/// not a lifeline: the drone is a client there, so the connection arrives
/// on its DHCP lease, never on the AP gateway address.
#[test]
fn a_lan_that_shares_the_ap_numbering_is_not_a_lifeline() {
    for (ip, local) in [
        ("192.168.4.37", Some("192.168.4.12")),
        ("192.168.7.42", Some("192.168.7.9")),
        ("192.168.4.37", None),
    ] {
        assert_eq!(
            class_on(ip, local),
            CallerClass::OperatorLan,
            "{ip} via {local:?}"
        );
    }
}

/// The route-derived local address names the interface a peer sits on.
#[test]
fn local_addr_toward_loopback_is_loopback() {
    let lo: IpAddr = "127.0.0.1".parse().unwrap();
    assert_eq!(local_addr_toward(lo), Some(lo));
}

/// A browser on a private LAN is an operator-LAN caller, distinct from the
/// lifelines, so the MAVLink proxies can stay lifeline-only while the HTTP
/// gate layers the PIN on top of it.
#[test]
fn a_private_lan_peer_is_an_operator_lan_caller() {
    for ip in [
        "192.168.1.10",
        "192.168.1.50",
        "10.0.0.5",
        "10.255.255.1",
        "172.16.4.4",
        "172.31.255.1",
        "::ffff:192.168.1.50",
        // Neighbouring subnets must not be taken for the lifelines by a
        // sloppy prefix match.
        "192.168.40.1",
        "192.168.70.1",
        "192.168.5.1",
        "192.168.6.1",
    ] {
        assert_eq!(class(ip), CallerClass::OperatorLan, "{ip}");
    }
}

/// Public-WAN and non-RFC1918 addresses are never operator-LAN callers.
#[test]
fn a_public_wan_peer_is_remote() {
    for ip in [
        "8.8.8.8",
        "203.0.113.5",  // documentation range
        "172.15.255.1", // just below 172.16/12
        "172.32.0.1",   // just above
        "2001:db8::1",
    ] {
        assert_eq!(class(ip), CallerClass::Remote, "{ip}");
    }
}

#[test]
fn only_on_box_and_lifelines_reach_an_unpaired_node_without_a_credential() {
    assert!(CallerClass::OnBox.is_first_boot_reach());
    assert!(CallerClass::Lifeline.is_first_boot_reach());
    assert!(!CallerClass::FleetHotspot.is_first_boot_reach());
    assert!(!CallerClass::OperatorLan.is_first_boot_reach());
    assert!(!CallerClass::Remote.is_first_boot_reach());
}

fn write_pairing(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("pairing.json");
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(body.as_bytes()).unwrap();
    path
}

#[test]
fn constant_time_eq_matches_byte_equality() {
    assert!(constant_time_eq(b"ados_secret", b"ados_secret"));
    assert!(!constant_time_eq(b"ados_secret", b"ados_secre1"));
    assert!(!constant_time_eq(b"ados_secret", b"xdos_secret"));
    assert!(!constant_time_eq(b"ados_secret", b"ados_secret_longer"));
    assert!(!constant_time_eq(b"ados_secret", b"short"));
    assert!(constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"", b"x"));
}

#[test]
fn absent_file_reads_as_unpaired() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        load_pairing(&dir.path().join("absent.json")),
        Pairing::Unpaired
    );
}

#[test]
fn paired_with_a_key_reads_as_paired() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_pairing(dir.path(), r#"{"paired": true, "api_key": "ados_secret"}"#);
    assert_eq!(load_pairing(&path), Pairing::Paired("ados_secret".into()));
}

#[test]
fn paired_without_a_key_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_pairing(dir.path(), r#"{"paired": true, "api_key": ""}"#);
    assert_eq!(load_pairing(&path), Pairing::Unreadable);
}

/// A file that exists but cannot be parsed is not "no pairing": it may be a
/// paired node's record on a failing card, and unpaired opens the claim.
#[test]
fn a_malformed_file_is_unreadable_and_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    for body in [
        "this is not json",
        "[]",
        r#"{"paired": true, "api_key": "k""#,
    ] {
        let path = write_pairing(dir.path(), body);
        assert_eq!(load_pairing(&path), Pairing::Unreadable, "{body}");
    }
    for caller in [
        CallerClass::Lifeline,
        CallerClass::OperatorLan,
        CallerClass::Remote,
    ] {
        assert_eq!(
            data_plane_access(&Pairing::Unreadable, caller, Some("anything")),
            Access::Unauthorized
        );
    }
    assert_eq!(
        data_plane_access(&Pairing::Unreadable, CallerClass::OnBox, None),
        Access::Accept
    );
}

#[test]
fn a_file_without_paired_true_is_unpaired() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_pairing(dir.path(), "{}");
    assert_eq!(load_pairing(&path), Pairing::Unpaired);
}

#[test]
fn unpaired_accepts_any_caller_at_this_layer() {
    for caller in [CallerClass::Remote, CallerClass::OperatorLan] {
        assert_eq!(
            data_plane_access(&Pairing::Unpaired, caller, None),
            Access::Accept
        );
        assert_eq!(
            data_plane_access(&Pairing::Unpaired, caller, Some("anything")),
            Access::Accept
        );
    }
}

#[test]
fn paired_on_box_accepts_without_a_key() {
    let p = Pairing::Paired("k".into());
    assert_eq!(
        data_plane_access(&p, CallerClass::OnBox, None),
        Access::Accept
    );
}

/// Only the local operator skips the key. A lifeline or LAN caller on a
/// paired node is off-box like any other.
#[test]
fn paired_non_on_box_callers_need_the_key() {
    let p = Pairing::Paired("ados_secret".into());
    for caller in [
        CallerClass::Lifeline,
        CallerClass::OperatorLan,
        CallerClass::Remote,
    ] {
        assert_eq!(
            data_plane_access(&p, caller, Some("ados_secret")),
            Access::Accept,
            "{caller:?} with the key"
        );
        assert_eq!(
            data_plane_access(&p, caller, None),
            Access::Unauthorized,
            "{caller:?} with no key"
        );
        assert_eq!(
            data_plane_access(&p, caller, Some("wrong")),
            Access::Unauthorized,
            "{caller:?} with a wrong key"
        );
    }
}
