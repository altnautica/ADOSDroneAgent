//! The parser and the hotspot selection over `iw phy` text.

use super::super::{ap_candidates, usb_order, WirelessIface};
use super::*;

const MT7921U: &str = include_str!("../../tests/fixtures/iw-phy/mt7921u.txt");
const AX101: &str = include_str!("../../tests/fixtures/iw-phy/ax101.txt");
const BCM43455: &str = include_str!("../../tests/fixtures/iw-phy/bcm43455.txt");
const RTL8812EU: &str = include_str!("../../tests/fixtures/iw-phy/rtl8812eu.txt");

fn one(text: &str) -> PhyCaps {
    let mut phys = parse(text);
    assert_eq!(phys.len(), 1);
    phys.remove(0)
}

#[test]
fn a_usb_adapter_with_5ghz_access_point_support() {
    let caps = one(MT7921U);
    assert_eq!(caps.name, "phy1");
    assert!(caps.ap && caps.hosts_5ghz() && caps.hosts_2ghz());
    let band = caps.band_5ghz.unwrap();
    assert_eq!(band.ht, Some(0x9ff));
    assert_eq!(band.vht, Some(0x3390_71b2));
    assert!(band.he_ap);
    for open in [36, 48, 149, 165] {
        assert!(band.usable(open), "{open}");
    }
    // Radar, switched off in this country, and not there at all. The numbers
    // of the 6 GHz band overlap 2.4 GHz and must not be read into it.
    for shut in [52, 100, 144, 169, 1, 37] {
        assert!(!band.usable(shut), "{shut}");
    }
    let low = caps.band_2ghz.unwrap();
    assert!(low.usable(1) && low.usable(13) && !low.usable(14));
    assert_eq!(low.channels.len(), 14);
}

/// The card says it supports access point mode, and may only listen on every
/// 5 GHz channel: it can host nothing there.
#[test]
fn a_card_that_may_not_transmit_first_cannot_host_5ghz() {
    let caps = one(AX101);
    assert!(caps.ap);
    assert!(!caps.hosts_5ghz());
    assert!(caps.hosts_2ghz());
}

#[test]
fn an_onboard_chip_reports_its_own_capability_words() {
    let caps = one(BCM43455);
    assert!(caps.hosts_5ghz());
    let band = caps.band_5ghz.unwrap();
    assert_eq!((band.ht, band.vht), (Some(0x1062), Some(0x1020)));
    assert!(!band.he_ap);
    assert_eq!(caps.band_2ghz.unwrap().ht, Some(0x1022));
}

#[test]
fn a_radio_without_access_point_mode_hosts_nothing() {
    let client = MT7921U
        .replace("\t\t * AP\n", "")
        .replace("\t\t * AP/VLAN\n", "");
    let caps = one(&client);
    assert!(!caps.ap && !caps.hosts_5ghz() && !caps.hosts_2ghz());
}

#[test]
fn every_wiphy_of_one_listing_is_read() {
    let both = format!("{AX101}{MT7921U}");
    let names: Vec<String> = parse(&both).into_iter().map(|p| p.name).collect();
    assert_eq!(names, ["phy0", "phy1"]);
    assert_eq!(parse(&both)[1], one(MT7921U));
    assert!(parse("").is_empty());
    assert!(parse("command failed: No such device (-19)\n").is_empty());
}

fn iface(name: &str, driver: &str, phy: &str, usb_path: Option<&str>) -> WirelessIface {
    WirelessIface {
        name: name.into(),
        driver: driver.into(),
        phy: Some(phy.into()),
        usb_path: usb_path.map(str::to_string),
        ..WirelessIface::default()
    }
}

/// A PC with its own card, two hotspot dongles and a flight radio: the dongles
/// come first, in port order, whatever their names; the flight radio, which can
/// host a hotspot as well as any, is never offered.
#[test]
fn the_flight_radio_is_never_offered_and_the_rest_follow_the_ports() {
    let phys: Vec<PhyCaps> = [
        (AX101, "phy0"),
        (MT7921U, "phy1"),
        (RTL8812EU, "phy2"),
        (MT7921U, "phy3"),
    ]
    .into_iter()
    .map(|(text, name)| PhyCaps {
        name: name.into(),
        ..one(text)
    })
    .collect();
    assert!(phys[2].hosts_5ghz(), "the flight radio could host one");
    let ifaces = [
        iface("wlan0", "rtl88x2eu", "phy2", Some("1-1.1")),
        iface("wlan1", "mt7921u", "phy3", Some("1-1.10")),
        iface("wlan2", "mt7921u", "phy1", Some("1-1.2")),
        iface("wlp2s0", "iwlwifi", "phy0", None),
        iface("wlan9", "mt7921u", "phy9", Some("1-4")),
    ];
    let names = |radio_iface| -> Vec<String> {
        ap_candidates(&ifaces, &phys, radio_iface)
            .into_iter()
            .map(|c| c.iface.name)
            .collect()
    };
    assert_eq!(
        names(None),
        ["wlan2", "wlan1", "wlp2s0"],
        "wlan9 has no listing, so nothing is known about it"
    );
    // The interface the radio says it took is refused whatever its driver.
    assert_eq!(names(Some("wlan2")), ["wlan1", "wlp2s0"]);
}

#[test]
fn ports_order_by_number_and_onboard_comes_last() {
    let mut paths = [
        None,
        Some("2-1"),
        Some("1-1.10"),
        Some("1-1.2"),
        Some("1-1"),
    ];
    paths.sort_by_key(|p| usb_order(*p));
    assert_eq!(
        paths,
        [
            Some("1-1"),
            Some("1-1.2"),
            Some("1-1.10"),
            Some("2-1"),
            None
        ]
    );
}
