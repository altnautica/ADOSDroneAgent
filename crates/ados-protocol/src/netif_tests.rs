//! Tests for [`super`] (the interface classifier).

use super::*;

fn ifaces(pairs: &[(&str, &str)]) -> Vec<WirelessIface> {
    pairs
        .iter()
        .map(|(n, d)| WirelessIface {
            name: (*n).to_string(),
            driver: (*d).to_string(),
            ..WirelessIface::default()
        })
        .collect()
}

#[test]
fn drivers_classify_from_the_generated_tables() {
    assert!(is_injection_driver("rtl88x2eu"));
    assert!(
        is_injection_driver("RTL8812EU"),
        "compare is case-insensitive"
    );
    assert!(!is_injection_driver("brcmfmac"));

    assert!(is_onboard_wifi_driver("brcmfmac"));
    assert!(
        is_onboard_wifi_driver("brcmfmac_sdio"),
        "the deny-set is prefix-matched"
    );
    assert!(is_onboard_wifi_driver("aic8800"));
    assert!(!is_onboard_wifi_driver("rtl88x2eu"));
}

#[test]
fn a_known_radio_id_is_a_wfb_adapter_whatever_driver_it_bound() {
    let (vid, pid, _) = WFB_COMPATIBLE[0];
    // A mainline driver outside the driver table, on a flight-radio id.
    assert!(is_wfb_adapter("rtw88_8822bu", Some((vid, pid))));
    // The driver table still answers when the ids could not be read.
    assert!(is_wfb_adapter("rtl88x2eu", None));
    // Management WiFi is denied before either table is consulted.
    assert!(!is_wfb_adapter("brcmfmac", Some((vid, pid))));
    assert!(!is_wfb_adapter("rtl88x2eu", Some((DENY_VID[0], 0x0001))));
    assert!(!is_wfb_adapter("rtw88_8822bu", Some((0x1234, 0x5678))));
}

#[test]
#[cfg(unix)]
fn usb_ids_are_read_from_the_parent_device_node() {
    let dir = tempfile::tempdir().unwrap();
    let device = dir.path().join("usb1").join("1-1");
    let interface = device.join("1-1:1.0");
    std::fs::create_dir_all(&interface).unwrap();
    std::fs::write(device.join("idVendor"), "0bda\n").unwrap();
    std::fs::write(device.join("idProduct"), "a81a\n").unwrap();
    let net = dir.path().join("net");
    std::fs::create_dir_all(net.join("wlan1")).unwrap();
    std::os::unix::fs::symlink(&interface, net.join("wlan1").join("device")).unwrap();
    assert_eq!(usb_vid_pid_in(&net, "wlan1"), Some((0x0BDA, 0xA81A)));
    assert_eq!(usb_vid_pid_in(&net, "eth0"), None);
}

/// The bug itself: the same two devices under both name orderings must
/// yield the same answer. Measured on the bench across three reboots.
#[test]
fn the_station_survives_the_names_racing() {
    let onboard_first = ifaces(&[("wlan0", "brcmfmac"), ("wlan1", "rtl88x2eu")]);
    let radio_first = ifaces(&[("wlan0", "rtl88x2eu"), ("wlan1", "brcmfmac")]);
    let station = |list| choose_station_interface(list, None, &[]);
    assert_eq!(station(&onboard_first).as_deref(), Some("wlan0"));
    assert_eq!(
        station(&radio_first).as_deref(),
        Some("wlan1"),
        "when the radio takes the wlan0 name a join must follow the onboard chip"
    );
    assert_eq!(station(&ifaces(&[("wlan0", "rtl88x2eu")])), None);
}

#[test]
fn a_join_leaves_the_flight_radio_and_the_hotspot_alone_when_it_can() {
    // Even if the driver were misclassified, the interface the radio says it
    // took is refused.
    let two = ifaces(&[("wlan0", "brcmfmac"), ("wlan1", "brcmfmac")]);
    assert_eq!(
        choose_station_interface(&two, Some("wlan0"), &[]).as_deref(),
        Some("wlan1")
    );
    // A computer with two hotspot adapters and its own card joins on the card.
    let desk = ifaces(&[
        ("wlan1", "mt7921u"),
        ("wlan2", "mt7921u"),
        ("wlp2s0", "iwlwifi"),
    ]);
    let hosting = ["wlan1".to_string(), "wlan2".to_string()];
    assert_eq!(
        choose_station_interface(&desk, None, &hosting).as_deref(),
        Some("wlp2s0")
    );
    // With one radio there is nothing else to take.
    let one = ifaces(&[("wlan0", "brcmfmac")]);
    assert_eq!(
        choose_station_interface(&one, None, &["wlan0".to_string()]).as_deref(),
        Some("wlan0")
    );
}

#[test]
fn the_radio_sidecar_is_read_and_blanks_are_not_a_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("wfb-stats.json");

    std::fs::write(&p, r#"{"interface":"wlan1","rssi":-36}"#).unwrap();
    assert_eq!(radio_interface_from(&p).as_deref(), Some("wlan1"));

    // A blank or absent field is "the radio has not said", NOT "no radio" —
    // it must not read as a verdict that some interface is free.
    std::fs::write(&p, r#"{"interface":"  "}"#).unwrap();
    assert_eq!(radio_interface_from(&p), None);
    std::fs::write(&p, r#"{"rssi":-36}"#).unwrap();
    assert_eq!(radio_interface_from(&p), None);
    assert_eq!(radio_interface_from(Path::new("/nope/absent.json")), None);
}

#[cfg(unix)]
#[test]
fn enumeration_is_sorted_and_skips_what_it_cannot_identify() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Two wireless ifaces created out of alphabetical order, plus one with
    // no driver link at all, plus a non-wireless one.
    for (name, driver) in [("wlan1", Some("rtl88x2eu")), ("wlan0", Some("brcmfmac"))] {
        let d = root.join(name);
        std::fs::create_dir_all(d.join("phy80211")).unwrap();
        if let Some(drv) = driver {
            let target = root.join("drivers").join(drv);
            std::fs::create_dir_all(&target).unwrap();
            std::fs::create_dir_all(d.join("device")).unwrap();
            std::os::unix::fs::symlink(&target, d.join("device").join("driver")).unwrap();
        }
    }
    std::fs::create_dir_all(root.join("wlan7").join("phy80211")).unwrap(); // no driver
    std::fs::create_dir_all(root.join("eth0")).unwrap(); // not wireless

    let found = list_wireless_in(root);
    assert_eq!(
        found,
        ifaces(&[("wlan0", "brcmfmac"), ("wlan1", "rtl88x2eu")]),
        "sorted, wireless only, and an unidentifiable iface is dropped"
    );
}

#[cfg(unix)]
#[test]
fn wired_ports_are_classified_by_device_not_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // (iface, device path fragment, driver, link type)
    let rigs = [
        ("end1", "platform/fe300000.ethernet", "rk_gmac-dwmac", "1"),
        ("enx001122334455", "usb1/1-1/1-1:1.0", "r8152", "1"),
        ("usb0", "platform/fe980000.usb/gadget", "g_ether", "1"),
        ("eth1", "usb1/1-2/1-2:1.0", "rndis_host", "1"),
        ("wwan0", "usb1/1-3/1-3:1.4", "qmi_wwan", "65534"),
    ];
    for (name, device, driver, link_type) in rigs {
        let dev = root.join("devices").join(device);
        let drv = root.join("drivers").join(driver);
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::create_dir_all(&drv).unwrap();
        std::os::unix::fs::symlink(&drv, dev.join("driver")).unwrap();
        let iface = root.join(name);
        std::fs::create_dir_all(&iface).unwrap();
        std::fs::write(iface.join("type"), format!("{link_type}\n")).unwrap();
        std::os::unix::fs::symlink(&dev, iface.join("device")).unwrap();
    }
    // A virtual bridge: Ethernet type, no backing device.
    std::fs::create_dir_all(root.join("br0")).unwrap();
    std::fs::write(root.join("br0").join("type"), "1\n").unwrap();

    assert_eq!(
        list_wired_in(root),
        vec!["end1".to_string(), "enx001122334455".to_string()],
        "gadget, tether, modem and virtual interfaces are not wired ports"
    );
}

/// What stays the same across boots is read beside the name that does not.
#[cfg(unix)]
#[test]
fn an_adapter_is_known_by_its_own_address_and_port() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    rig(
        root,
        "wlan1",
        "usb1/1-1.2/1-1.2:1.3",
        "mt7921u",
        Some(("0e8d", "7961")),
        true,
    );
    let net = root.join("net");
    let phy = net.join("wlan1").join("phy80211");
    std::fs::write(phy.join("name"), "phy3\n").unwrap();
    std::fs::write(phy.join("macaddress"), "00:C0:CA:00:00:01\n").unwrap();
    // A network manager randomized the interface's current address.
    std::fs::write(net.join("wlan1").join("address"), "5e:11:22:33:44:55\n").unwrap();
    assert_eq!(
        list_wireless_in(&net),
        [WirelessIface {
            name: "wlan1".into(),
            driver: "mt7921u".into(),
            phy: Some("phy3".into()),
            mac: Some("00:c0:ca:00:00:01".into()),
            usb_path: Some("1-1.2".into()),
            usb_id: Some((0x0e8d, 0x7961)),
        }]
    );

    // A chip with no address of its own gets a new made-up one at every boot;
    // the interface keeps the pinned one.
    std::fs::write(phy.join("macaddress"), "8a:11:22:33:44:55\n").unwrap();
    std::fs::write(net.join("wlan1").join("address"), "00:c0:ca:00:00:09\n").unwrap();
    assert_eq!(
        list_wireless_in(&net)[0].mac.as_deref(),
        Some("00:c0:ca:00:00:09")
    );

    std::fs::create_dir_all(net.join("br-ados").join("brif").join("wlan1")).unwrap();
    assert_eq!(bridge_ports_in(&net, HOTSPOT_BRIDGE), ["wlan1"]);
    assert!(bridge_ports_in(&net, "br-none").is_empty());
}

/// One netdev under `root`: link type, a backing device at `device` (relative
/// to `root/devices`) bound to `driver`, optional USB ids on the device node's
/// parent, and an 802.11 marker when `wireless`.
#[cfg(unix)]
fn rig(
    root: &Path,
    name: &str,
    device: &str,
    driver: &str,
    ids: Option<(&str, &str)>,
    wireless: bool,
) {
    let dev = root.join("devices").join(device);
    let drv = root.join("drivers").join(driver);
    std::fs::create_dir_all(&dev).unwrap();
    std::fs::create_dir_all(&drv).unwrap();
    std::os::unix::fs::symlink(&drv, dev.join("driver")).unwrap();
    if let Some((vid, pid)) = ids {
        let parent = dev.parent().unwrap();
        std::fs::write(parent.join("idVendor"), format!("{vid}\n")).unwrap();
        std::fs::write(parent.join("idProduct"), format!("{pid}\n")).unwrap();
    }
    let iface = root.join("net").join(name);
    std::fs::create_dir_all(&iface).unwrap();
    std::fs::write(iface.join("type"), "1\n").unwrap();
    if wireless {
        std::fs::create_dir_all(iface.join("phy80211")).unwrap();
    }
    std::os::unix::fs::symlink(&dev, iface.join("device")).unwrap();
}

#[cfg(unix)]
#[test]
fn mesh_capable_two_rtl_usb_true() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    rig(
        root,
        "wlan1",
        "usb1/1-1/1-1:1.0",
        "rtl88x2eu",
        Some(("0bda", "a81a")),
        true,
    );
    rig(
        root,
        "wlan2",
        "usb1/1-2/1-2:1.0",
        "rtl88x2eu",
        Some(("0bda", "a81a")),
        true,
    );
    assert!(mesh_capable_in(&root.join("net")));
}

#[cfg(unix)]
#[test]
fn mesh_capable_rtl_plus_brcmfmac_false() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    rig(
        root,
        "wlan0",
        "platform/mmc1/mmc1:0001:1",
        "brcmfmac",
        None,
        true,
    );
    rig(
        root,
        "wlan1",
        "usb1/1-1/1-1:1.0",
        "rtl88x2eu",
        Some(("0bda", "a81a")),
        true,
    );
    assert!(!mesh_capable_in(&root.join("net")));
}

#[cfg(unix)]
#[test]
fn cellular_qmi_named_wwp_found() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    rig(
        root,
        "wwp0s20u4i4",
        "usb1/1-4/1-4:1.4",
        "qmi_wwan",
        Some(("2c7c", "0125")),
        false,
    );
    rig(
        root,
        "eth0",
        "platform/fe300000.ethernet",
        "stmmaceth",
        None,
        false,
    );
    // `option` on a non-modem vendor is a generic serial device, not an uplink.
    rig(
        root,
        "ttyx0",
        "usb1/1-5/1-5:1.0",
        "option",
        Some(("1234", "5678")),
        false,
    );
    rig(
        root,
        "wwan1",
        "usb1/1-6/1-6:1.0",
        "option",
        Some(("1199", "9071")),
        false,
    );
    assert_eq!(
        list_cellular_in(&root.join("net")),
        vec!["wwan1".to_string(), "wwp0s20u4i4".to_string()]
    );
}

#[cfg(unix)]
#[test]
fn usb0_gadget_excluded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    rig(
        root,
        "usb0",
        "platform/fe980000.usb/gadget",
        "cdc_ncm",
        None,
        false,
    );
    rig(
        root,
        "usb1",
        "platform/fe980000.udc/net",
        "rndis_host",
        None,
        false,
    );
    assert!(list_cellular_in(&root.join("net")).is_empty());
}

#[cfg(unix)]
#[test]
fn a_flight_radio_without_a_network_interface_is_seen_on_usb() {
    let usb = tempfile::tempdir().unwrap();
    let plug = |port: &str, vid: &str, pid: &str| {
        let dir = usb.path().join(port);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("idVendor"), format!("{vid}\n")).unwrap();
        std::fs::write(dir.join("idProduct"), format!("{pid}\n")).unwrap();
    };
    std::fs::create_dir(usb.path().join("1-1:1.0")).unwrap();
    plug("1-1", "0e8d", "7961");
    assert!(!flight_radio_plugged_in(usb.path()));
    plug("1-2", "0bda", "a81a");
    assert!(flight_radio_plugged_in(usb.path()));
}
