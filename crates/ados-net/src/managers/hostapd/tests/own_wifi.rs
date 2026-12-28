//! The hotspot and the node's own Wi-Fi connection.

use super::super::own_wifi::Patience;
use super::*;

const LONG: Duration = Duration::from_secs(3600);

/// A manager that waits an hour for the node's own network.
fn patient(host: &Arc<FakeHost>, hotspot: serde_json::Value) -> HostapdManager {
    let mut m = host.manager(hotspot);
    m.own.patience.away_for = LONG;
    m
}

fn dropin(host: &FakeHost) -> String {
    std::fs::read_to_string(host.path("nm").join("90-ados-hotspot.conf")).unwrap_or_default()
}

fn kept(m: &HostapdManager) -> bool {
    let error = m.radios(true)[0].error.clone().unwrap_or_default();
    m.keeps_own_wifi() && error.contains("own Wi-Fi connection")
}

const ONBOARD: &str = "00:c0:ca:00:00:29";

/// The operator reaches the box over its built-in card. The router reboots, and
/// for a moment the card is free.
#[tokio::test]
async fn a_dropped_connection_does_not_cost_the_box_its_own_wifi() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), onboard("wlan0")]);
    host.save_network("", "Home");
    host.join("wlan0", true);
    let mut m = patient(&host, json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);

    host.join("wlan0", false);
    settle(&mut m).await;
    // However long it lasts: the dongle hosts, so this card is not needed.
    m.own.patience.away_for = Duration::ZERO;
    settle(&mut m).await;
    // And after a reboot with the router still away.
    let mut rebooted = host.manager(json!({}));
    settle(&mut rebooted).await;
    for m in [&m, &rebooted] {
        assert_eq!(state(m), [up("a", 36)]);
    }
    assert!(!dropin(&host).contains(ONBOARD), "{}", dropin(&host));
    let touched = |c: &String| c.contains("wlan0");
    assert_eq!(host.changes().iter().filter(|c| touched(c)).count(), 0);
}

/// A dongle can carry the box's own Wi-Fi too. It is known by having been
/// joined, and is the hotspot's again once its network is forgotten.
#[tokio::test]
async fn a_dongle_that_was_joined_stays_the_boxs_own() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    host.save_network("", "Home");
    host.join("wlan2", true);
    settle(&mut patient(&host, json!({}))).await;
    host.join("wlan2", false);
    let mut m = patient(&host, json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);

    host.forget_networks();
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36), up("b", 149)]);

    // A network tied to an adapter that never joined it keeps that one.
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    host.save_network("wlan1", "Home");
    let mut m = patient(&host, json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);
    assert!(host.conf("a").contains("interface=wlan2\n"));
}

#[tokio::test]
async fn the_only_adapter_is_lent_after_its_network_is_long_gone_and_goes_back() {
    let host = FakeHost::new(vec![onboard("wlan0")]);
    host.save_network("", "Home");
    let mut m = patient(&host, json!({}));
    settle(&mut m).await;
    assert!(kept(&m) && host.active().is_empty());

    m.own.patience.away_for = Duration::ZERO;
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);
    assert!(!dropin(&host).contains(ONBOARD), "lent, not taken");
    host.changes();

    // Its network is back, but a drone flies on the hotspot.
    host.set_in_range(&["Cafe", "Home"]);
    m.own.patience.away_for = LONG;
    m.tick(true, None, true).await;
    assert!(m.all_up() && host.changes().is_empty());
    settle(&mut m).await;
    assert!(kept(&m) && host.active().is_empty());
    assert!(host
        .changes()
        .contains(&"nmcli device set wlan0 managed yes".to_string()));
}

/// Nobody on it and its network not seen: it goes back anyway now and then,
/// because an adapter that hosts cannot always look, and a network can be
/// hidden.
#[tokio::test]
async fn a_lent_adapter_nobody_uses_goes_back() {
    let host = FakeHost::new(vec![onboard("wlan0")]);
    host.save_network("", "Home");
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    m.own.patience = Patience {
        away_for: LONG,
        unused_for: Duration::from_millis(50),
        ..m.own.patience
    };
    host.set_stations("wlan0", 1);
    settle(&mut m).await;
    assert!(m.all_up(), "in use");
    host.set_stations("wlan0", 0);
    tokio::time::sleep(Duration::from_millis(60)).await;
    settle(&mut m).await;
    assert!(kept(&m));
}

#[tokio::test]
async fn a_restart_gives_a_lent_adapter_back_unless_a_drone_may_fly_on_it() {
    let host = FakeHost::new(vec![onboard("wlan0")]);
    host.save_network("", "Home");
    settle(&mut host.manager(json!({}))).await;
    host.changes();

    let mut flying = patient(&host, json!({}));
    flying.tick(true, None, true).await;
    assert!(flying.all_up());
    assert!(!dropin(&host).contains(ONBOARD));
    assert!(host.changes().iter().all(|c| !c.starts_with("systemctl")));

    let mut landed = patient(&host, json!({}));
    settle(&mut landed).await;
    assert!(kept(&landed) && host.active().is_empty());
}

/// Naming the adapter is the operator's own decision.
#[tokio::test]
async fn a_radio_that_names_the_boxs_own_adapter_gets_it() {
    let host = FakeHost::new(vec![onboard("wlan0"), dongle("wlan1", 1)]);
    host.save_network("", "Home");
    let radios = json!({"radios": [{"id": "x", "match": ONBOARD, "channel": 6}]});
    let mut m = patient(&host, radios);
    settle(&mut m).await;
    assert_eq!(state(&m), [up("x", 6)]);
    // One that names none is an automatic choice like any other.
    let mut m = patient(&host, json!({"radios": [{"id": "x", "channel": 6}]}));
    settle(&mut m).await;
    assert!(host.conf("x").contains("interface=wlan1\n"));
    assert!(m.all_up());
}
