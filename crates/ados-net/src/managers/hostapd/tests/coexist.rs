//! The hotspot beside a long-range radio that runs on several channels.

use super::*;

/// `(id, channel, width)` of every radio.
fn places(m: &HostapdManager) -> Vec<(String, u16, u16)> {
    m.radios(true)
        .into_iter()
        .map(|r| (r.id, r.channel, r.width_mhz))
        .collect()
}

fn at(id: &str, channel: u16, width: u16) -> (String, u16, u16) {
    (id.to_string(), channel, width)
}

/// From the first start, before the long-range radio has said anything, so that
/// nothing moves when it does or when more groups come.
#[tokio::test]
async fn automatic_radios_start_clear_of_the_long_range_radio() {
    let host = FakeHost::new(vec![
        dongle("wlan1", 1),
        dongle("wlan2", 2),
        flight_radio("wlan0"),
    ]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert_eq!(places(&m), [at("a", 36, 40), at("b", 44, 40)]);
    let conf = host.conf("b");
    assert!(conf.contains("channel=44\n") && conf.contains("vht_oper_chwidth=0\n"));
    host.changes();
    for channels in [&[149][..], &[149, 153], &[149, 153, 161, 165], &[157]] {
        m.set_radio_groups(channels.iter().copied().collect());
        settle(&mut m).await;
        assert!(m.warnings().is_empty() && m.pending().is_none());
    }
    assert_eq!(host.changes(), Vec::<String>::new());
}

/// Wherever the long-range radio is, two places are left that it does not touch.
#[tokio::test]
async fn automatic_radios_find_room_beside_any_channel() {
    for (flight, want) in [
        (vec![36], [149, 157]),
        (vec![48], [149, 157]),
        (vec![165], [36, 44]),
        (vec![36, 149], [44, 157]),
        (vec![100], [36, 44]),
    ] {
        let host = FakeHost::new(vec![
            dongle("wlan1", 1),
            dongle("wlan2", 2),
            flight_radio("wlan0"),
        ]);
        let mut m = host.manager_with_grace(Duration::ZERO);
        m.configure(HotspotConfig {
            flight_channel: flight[0],
            ..config(json!({}))
        });
        if flight.len() > 1 {
            m.set_radio_groups(flight.iter().copied().collect());
        }
        settle(&mut m).await;
        let on = places(&m);
        assert_eq!(
            on,
            [at("a", want[0], 40), at("b", want[1], 40)],
            "{flight:?}"
        );
        assert!(m.warnings().is_empty());
    }
}

#[test]
fn the_long_range_channel_comes_from_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    let channel = || HotspotConfig::load(&path).unwrap().flight_channel;
    assert_eq!(channel(), 149);
    std::fs::write(&path, "video:\n  wfb:\n    channel: 40\n").unwrap();
    assert_eq!(channel(), 40);
    std::fs::write(
        &path,
        "video:\n  wfb:\n    channel: 40\n    rendezvous_channel: 161\n",
    )
    .unwrap();
    assert_eq!(channel(), 161);
}

/// An operator's channel and width stand, and an overlap is said.
#[tokio::test]
async fn a_configured_radio_stays_and_its_overlap_is_reported() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    let radios = json!([{"id": "x", "channel": 36}, {"id": "y", "channel": 157, "width_mhz": 40}]);
    let mut m = host.manager(json!({ "radios": radios }));
    settle(&mut m).await;
    host.changes();
    m.set_radio_groups([149, 153, 161, 165].into());
    // Armed or not, nothing changes, so nothing is pending.
    m.tick(true, None, true).await;
    assert_eq!(m.pending(), None);
    assert_eq!(host.changes(), Vec::<String>::new());
    assert_eq!(places(&m), [at("x", 36, 80), at("y", 157, 40)]);
    let warnings = m.warnings();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("radio y") && warnings[0].ends_with("channel 161"));
}

/// One long-range channel is enough to be in the way.
#[tokio::test]
async fn an_overlap_with_the_only_long_range_channel_is_reported() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), flight_radio("wlan0")]);
    let mut m = host.manager(json!({"radios": [{"id": "x", "channel": 153}]}));
    settle(&mut m).await;
    assert_eq!(places(&m), [at("x", 153, 80)]);
    assert_eq!(m.warnings().len(), 1);
    assert!(m.warnings()[0].ends_with("channel 149"));
}
