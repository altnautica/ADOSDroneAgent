//! Asking the radio, and which radio runs which hostapd.

use super::super::testing::seed_tx;
use super::*;

#[test]
fn iw_info_flags_an_unusable_answer() {
    let up = parse_iw_info(
        "Interface wlan0\n\ttype AP\n\tchannel 36 (5180 MHz), width: 80 MHz, center1: 5210 MHz\n",
    );
    assert!(up.probe_ok);
    assert_eq!(up.iface_type.as_deref(), Some("AP"));
    assert_eq!(up.operating_channel, Some(36));
    // In AP mode but with no channel context: hostapd is alive, the BSS is
    // not. That distinction is the whole point of reading the channel line.
    let idle = parse_iw_info("Interface wlan0\n\ttype AP\n\ttxpower 31.00 dBm\n");
    assert!(idle.probe_ok && idle.operating_channel.is_none());
    // No `type` line at all: the probe did not answer, and nothing may be
    // concluded from it.
    assert!(!parse_iw_info("command failed: No such device (-19)\n").probe_ok);
}

#[test]
fn a_flat_transmit_counter_accumulates_and_a_moving_one_resets_the_window() {
    let t0 = Instant::now();
    let at = |s| t0 + Duration::from_secs(s);
    let mut slot = None;
    let mut observe = |reading, now| health::observe_tx(&mut slot, reading, now);
    assert_eq!(observe(Some(100), t0), Some(Duration::ZERO));
    assert_eq!(observe(Some(100), at(31)), Some(Duration::from_secs(31)));
    assert_eq!(observe(Some(101), at(32)), Some(Duration::ZERO));
    // An unreadable counter is a GAP, not elapsed flatness: it clears the
    // baseline so a transient read failure cannot age into a stall verdict.
    assert_eq!(observe(None, at(33)), None);
    assert_eq!(observe(Some(101), at(99)), Some(Duration::ZERO));
}

/// mac80211 does not account beacons into the netdev counter, so an idle radio
/// sits flat forever; with a client on it, flat means wedged.
#[tokio::test]
async fn a_flat_counter_is_a_stall_only_with_a_client_on_the_radio() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    seed_tx(&host.path("net"), "wlan1", 7);
    let mut verdict_with = async |stations| {
        host.set_stations("wlan1", stations);
        m.live.get_mut("a").unwrap().tx = Some(health::TxSample {
            packets: 7,
            flat_since: Instant::now() - health::TX_STALL_WINDOW * 4,
        });
        m.check_liveness("a", "wlan1").await
    };
    assert_eq!(
        verdict_with(0).await,
        ApLiveness::Radiating { channel: Some(36) }
    );
    assert_eq!(
        verdict_with(1).await,
        ApLiveness::Stalled("tx_flat_with_stations")
    );
}

#[test]
fn an_interface_names_its_hostapd_unit() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("b.conf"),
        "interface=wlan2\nbssid=00:c0:ca:00:00:02\n",
    )
    .unwrap();
    let unit = |iface| handoff::hosting_unit_in(dir.path(), iface);
    assert_eq!(unit("wlan2").as_deref(), Some("ados-hostapd@b.service"));
    assert_eq!(unit("wlan"), None);
    assert_eq!(handoff::served_adapters(dir.path())["b"], mac(2));
    assert_eq!(
        handoff::hosting_unit_in(std::path::Path::new("/nonexistent"), "wlan2"),
        None
    );
}

#[tokio::test]
async fn hostapd_that_runs_without_broadcasting_is_restarted_alone() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    host.changes();
    host.wedge("wlan1", true);
    // It had its time to come up long ago.
    m.live.get_mut("a").unwrap().started = None;
    m.tick(true, None, false).await;
    assert_eq!(host.changes(), ["systemctl restart ados-hostapd@a.service"]);
    let rows = m.radios(true);
    assert!(!find(&rows, "a").up && find(&rows, "b").up);
    let error = find(&rows, "a").error.as_deref().unwrap();
    assert!(error.contains("ados-hostapd@a"), "{error}");
    // Just restarted: it is given time, not restarted every pass.
    m.tick(true, None, false).await;
    assert_eq!(host.changes(), Vec::<String>::new());
    host.wedge("wlan1", false);
    m.tick(true, None, false).await;
    assert_eq!(find(&m.radios(true), "a").error, None);
    assert!(m.all_up());
}

#[tokio::test]
async fn hostapd_that_died_is_started_again_and_named() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    host.kill("ados-hostapd@a.service");
    m.tick(true, None, false).await;
    assert!(m.radios(true)[0]
        .error
        .as_deref()
        .unwrap()
        .contains("does not start"));
    m.tick(true, None, false).await;
    assert_eq!(state(&m), [up("a", 36)]);
}
