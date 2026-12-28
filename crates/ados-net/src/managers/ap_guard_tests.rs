//! Tests for the hotspot's owner.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::managers::hostapd::testing::{dongle, flight_radio, onboard, FakeHost};
use crate::managers::read_hotspot_from;

/// The drones' armed state, as a test sets it.
#[derive(Default)]
struct Armed(AtomicBool);

impl ArmedProbe for Armed {
    fn treated_as_armed(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

fn guard(host: &Arc<FakeHost>) -> SetupApGuard {
    guard_with(host, Arc::default())
}

fn guard_with(host: &Arc<FakeHost>, armed: Arc<Armed>) -> SetupApGuard {
    SetupApGuard::with_paths(
        host.manager_with_grace(Duration::ZERO),
        armed,
        GuardPaths {
            config: host.path("config.yaml"),
            enabled: host.path("hotspot-enabled"),
            claimed: host.path("ap-was-enabled"),
            sidecar: host.path("ap-guard.json"),
            run_dir: host.path(""),
        },
    )
}

fn switch(host: &FakeHost, on: bool) {
    let marker = host.path("hotspot-enabled");
    if on {
        std::fs::write(marker, b"").unwrap();
    } else {
        std::fs::remove_file(marker).unwrap();
    }
}

fn published(host: &FakeHost) -> HotspotStatus {
    read_hotspot_from(&host.path("ap-guard.json")).unwrap()
}

#[test]
fn only_a_lone_radio_that_is_a_client_stands_down() {
    assert_eq!(decide(1, true), (true, REASON_STANDDOWN));
    // The AP is the lifeline: keep it.
    assert_eq!(decide(1, false), (false, REASON_NO_CLIENT_UPLINK));
    for (phys, client) in [(0, false), (0, true), (2, false), (2, true)] {
        assert_eq!(decide(phys, client), (false, REASON_NOT_SINGLE_RADIO));
    }
}

#[tokio::test]
async fn the_hotspot_follows_the_operators_switch() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let guard = guard(&host);
    guard.tick().await;
    assert!(host.active().is_empty(), "off until asked for");
    assert!(!published(&host).radios[0].up);

    switch(&host, true);
    guard.tick().await;
    guard.tick().await;
    let status = published(&host);
    assert_eq!(status.ssid, "ADOS-GS-58C2");
    assert!(status.radios[0].up);

    switch(&host, false);
    guard.tick().await;
    assert!(host.active().is_empty());
}

/// The flight radio is a Wi-Fi chip too. Counted, it made a node with one usable
/// radio look like it had a second one to host the hotspot on.
#[tokio::test]
async fn the_flight_radio_does_not_count_as_a_second_wifi_radio() {
    let host = FakeHost::new(vec![onboard("wlan0"), flight_radio("wlan1")]);
    switch(&host, true);
    let guard = guard(&host);
    guard.tick().await;
    guard.tick().await;
    assert!(published(&host).radios[0].up);

    // The one radio joins a network: the hotspot gives way, and takes the
    // station's address with it.
    std::fs::write(host.path("ap-was-enabled"), "wlan0\n").unwrap();
    guard.tick().await;
    let status = published(&host);
    assert_eq!(status.wifi_phy_count, 1);
    assert!(status.standing_down && status.client_uplink_active);
    assert_eq!(status.reason, REASON_STANDDOWN);
    assert!(host.active().is_empty() && !host.bridge_up());

    // The claim outlives nothing but the join: a restarted daemon drops it, and
    // sees a client that is still connected on the radio itself.
    host.join("wlan0", true);
    guard.forget_stale_claim();
    guard.tick().await;
    assert!(published(&host).standing_down);
    host.join("wlan0", false);
    guard.tick().await;
    guard.tick().await;
    assert!(published(&host).radios[0].up);
}

#[tokio::test]
async fn an_edited_config_is_picked_up_and_a_broken_one_changes_nothing() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    switch(&host, true);
    let guard = guard(&host);
    let write = |body: &str, age: u64| {
        let path = host.path("config.yaml");
        std::fs::write(&path, body).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    };
    write("network:\n  hotspot:\n    ssid: ADOS-GS-ONE\n", 30);
    guard.tick().await;
    assert_eq!(published(&host).ssid, "ADOS-GS-ONE");
    write(
        "network:\n  hotspot:\n    ssid: ADOS-GS-TWO\n    radios: [{id: x, channel: 149}]\n",
        20,
    );
    guard.tick().await;
    guard.tick().await;
    let status = published(&host);
    assert_eq!(status.ssid, "ADOS-GS-TWO");
    assert_eq!(
        (status.radios[0].id.as_str(), status.radios[0].up),
        ("x", true)
    );

    host.changes();
    write("network: [unterminated\n", 10);
    guard.tick().await;
    assert_eq!(published(&host).ssid, "ADOS-GS-TWO");
    assert!(host.changes().is_empty());
}

#[tokio::test]
async fn an_applied_change_answers_for_the_radio() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let guard = guard(&host);
    // Switched off, there is nothing to wait for.
    assert_eq!(guard.apply(None).await, Ok(()));
    switch(&host, true);
    assert_eq!(guard.apply(Some("walkwalk1")).await, Ok(()));
    assert!(published(&host).radios[0].up);
    assert!(host.conf("a").contains("wpa_passphrase=walkwalk1\n"));

    let refused = guard.apply(Some("x\nwpa=0xxxxx")).await.unwrap_err();
    assert!(refused.starts_with("E_AP_INVALID_CONFIG"), "{refused}");
    assert!(host.conf("a").contains("wpa_passphrase=walkwalk1\n"));
}

/// A hotspot asked for that does not come up is an error, never a view that
/// quietly reads off.
#[tokio::test]
async fn a_hotspot_with_no_adapter_is_a_failed_start() {
    let host = FakeHost::new(vec![]);
    switch(&host, true);
    let guard = guard(&host).with_start_budget(Duration::ZERO);
    assert_eq!(
        guard.apply(None).await,
        Err("E_AP_START_FAILED".to_string())
    );
    let status = published(&host);
    let error = status.radios[0].error.as_deref().unwrap();
    assert!(error.contains("plugged in"), "{error}");
}

/// The field names every other process reads, and that a daemon that is gone is
/// not quoted.
#[tokio::test]
async fn the_published_state_has_a_fixed_shape_and_expires() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    switch(&host, true);
    let guard = guard(&host);
    guard.tick().await;
    guard.tick().await;
    let path = host.path("ap-guard.json");
    let body: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        body["radios"][0],
        serde_json::json!({
            "id": "a", "match": "", "iface": "wlan1", "bssid": "00:c0:ca:00:00:01",
            "channel": 36, "width_mhz": 80, "standard": "ac", "max_stations": 15,
            "up": true, "error": null,
        })
    );
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
    assert_eq!(read_hotspot_from(&path), None);
    assert_eq!(read_hotspot_from(&host.path("absent.json")), None);
}

fn receive_on(host: &FakeHost, channels: &[u8]) {
    use ados_protocol::radio_groups::{RadioGroupStatus, RADIO_GROUPS_FILE, RADIO_GROUPS_VERSION};
    let groups = channels.iter().map(|&channel| RadioGroupStatus {
        channel,
        ..Default::default()
    });
    let doc = RadioGroupsDoc {
        groups: groups.collect(),
        v: RADIO_GROUPS_VERSION,
        ..Default::default()
    };
    std::fs::write(
        host.path(RADIO_GROUPS_FILE),
        serde_json::to_vec(&doc).unwrap(),
    )
    .unwrap();
}

fn on_air(host: &FakeHost) -> Vec<(u16, u16)> {
    let radios = published(host).radios;
    assert!(radios.iter().all(|r| r.up));
    radios.iter().map(|r| (r.channel, r.width_mhz)).collect()
}

/// The units started, stopped or restarted since the last look: what a client on
/// the hotspot would notice.
fn unit_changes(host: &FakeHost) -> Vec<String> {
    let mut changes = host.changes();
    changes.retain(|c| c.starts_with("systemctl"));
    changes
}

/// A running hotspot on two adapters, one radio group, and its guard.
async fn running(armed: &Arc<Armed>) -> (Arc<FakeHost>, SetupApGuard) {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    switch(&host, true);
    receive_on(&host, &[149]);
    let guard = guard_with(&host, armed.clone());
    guard.tick().await;
    guard.tick().await;
    assert_eq!(on_air(&host), WIDE);
    host.changes();
    (host, guard)
}

const WIDE: [(u16, u16); 2] = [(36, 80), (149, 80)];
const BESIDE: [(u16, u16); 2] = [(36, 40), (44, 40)];

/// Making room restarts the hotspot, so it waits for the drones to land; a
/// restarted daemon waits too.
#[tokio::test]
async fn making_room_for_radio_groups_waits_until_no_drone_is_armed() {
    let armed = Arc::new(Armed(AtomicBool::new(true)));
    let (host, flying) = running(&armed).await;
    receive_on(&host, &[149, 153]);
    flying.tick().await;
    let restarted = guard_with(&host, armed.clone());
    restarted.tick().await;
    assert_eq!(unit_changes(&host), Vec::<String>::new());
    assert_eq!(on_air(&host), WIDE);
    let pending = published(&host).pending.unwrap();
    assert!(
        pending.contains("once every drone is disarmed"),
        "{pending}"
    );

    // The relayed MAVLink says disarmed, but a drone on the hotspot does not.
    armed.0.store(false, Ordering::Relaxed);
    let fleet = |armed: bool| {
        let body = serde_json::json!({"members": [{"armed": null}, {"armed": armed}]});
        std::fs::write(host.path(FLEET_MEMBERS_JSON), body.to_string()).unwrap();
    };
    fleet(true);
    restarted.tick().await;
    assert!(unit_changes(&host).is_empty() && published(&host).pending.is_some());

    fleet(false);
    restarted.tick().await;
    restarted.tick().await;
    assert_eq!(on_air(&host), BESIDE);
    assert_eq!(published(&host).pending, None);
}

/// Neither a receive plane that stops or restarts, nor a daemon that starts
/// while nothing can be read of the groups, touches a hotspot in use.
#[tokio::test]
async fn a_missing_old_or_returning_group_document_changes_nothing() {
    let armed = Arc::new(Armed::default());
    let (host, guard) = running(&armed).await;
    receive_on(&host, &[149, 153]);
    guard.tick().await;
    guard.tick().await;
    assert_eq!(on_air(&host), BESIDE);
    host.changes();

    let path = host.path("radio-groups.json");
    receive_on(&host, &[149]);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
    guard.tick().await;
    std::fs::remove_file(&path).unwrap();
    guard.tick().await;
    guard_with(&host, armed.clone()).tick().await;
    for channels in [&[][..], &[149], &[149, 153, 161], &[149, 153, 161, 165]] {
        receive_on(&host, channels);
        guard.tick().await;
    }
    assert_eq!(unit_changes(&host), Vec::<String>::new());
    assert_eq!(on_air(&host), BESIDE);
}

/// One long-range channel is kept clear too, once it has stayed put, and on the
/// same terms.
#[tokio::test]
async fn one_radio_group_that_stays_is_given_room() {
    let armed = Arc::new(Armed(AtomicBool::new(true)));
    let (host, mut guard) = running(&armed).await;
    // It has been on 149 for longer than this, and hops: the wait starts over.
    guard.one_group_settles = Duration::from_millis(40);
    tokio::time::sleep(Duration::from_millis(50)).await;
    receive_on(&host, &[153]);
    guard.tick().await;
    assert_eq!(published(&host).pending, None);
    tokio::time::sleep(Duration::from_millis(50)).await;
    guard.tick().await;
    assert_eq!(on_air(&host), WIDE);
    assert!(published(&host).pending.is_some());

    armed.0.store(false, Ordering::Relaxed);
    guard.tick().await;
    guard.tick().await;
    assert_eq!(on_air(&host), BESIDE);
}

/// Switching the hotspot on where the only adapter is the box's own Wi-Fi is not
/// a failed start: the answer says why it waits.
#[tokio::test]
async fn a_hotspot_that_waits_for_the_boxs_own_wifi_answers_at_once() {
    let host = FakeHost::new(vec![onboard("wlan0")]);
    host.save_network("", "Home");
    host.join("wlan0", true);
    switch(&host, true);
    let guard = guard(&host);
    guard.tick().await;
    host.join("wlan0", false);
    guard.hotspot.lock().await.manager.be_patient();
    assert_eq!(guard.apply(None).await, Ok(()));
    let status = published(&host);
    let error = status.radios[0].error.as_deref().unwrap();
    assert!(error.contains("own Wi-Fi connection"), "{error}");
}

#[tokio::test]
async fn a_hotspot_that_is_not_running_makes_room_at_once() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    switch(&host, true);
    receive_on(&host, &[149, 153]);
    let guard = guard_with(&host, Arc::new(Armed(AtomicBool::new(true))));
    guard.tick().await;
    guard.tick().await;
    assert_eq!(on_air(&host), [(36, 40)]);
}
