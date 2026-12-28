use super::*;

#[test]
fn a_conflicting_secret_is_settled_not_retried() {
    assert_eq!(secret_outcome(409), Ok(SecretOutcome::Conflict));
    assert_eq!(secret_outcome(200), Ok(SecretOutcome::Held));
    assert!(secret_outcome(503).is_err());
}

fn slot(device_id: &str, slot: u8) -> FleetSlot {
    FleetSlot {
        slot,
        device_id: device_id.to_string(),
        paired_at_ms: 0,
        relay_secret: None,
        ..Default::default()
    }
}

#[test]
fn a_drone_that_has_never_acknowledged_is_told_its_slot() {
    let slots = vec![slot("aaaa", 1), slot("bbbb", 2)];
    let got = decide_tick(&slots, 7, &BTreeMap::new());
    assert_eq!(got.len(), 2);
    assert_eq!((got[0].fleet_id, got[0].slot), (7, 1));
    assert_eq!((got[1].fleet_id, got[1].slot), (7, 2));
}

#[test]
fn a_fleet_that_already_agrees_costs_nothing() {
    // The reconciler runs forever, so the steady state has to be silent —
    // otherwise it is a standing airtime cost on a shared radio.
    let slots = vec![slot("aaaa", 1), slot("bbbb", 2)];
    let confirmed = BTreeMap::from([("aaaa".into(), (7, 1u8)), ("bbbb".into(), (7, 2u8))]);
    assert!(decide_tick(&slots, 7, &confirmed).is_empty());
}

#[test]
fn a_drone_holding_the_wrong_slot_is_corrected() {
    // The case that matters: two drones sharing one slot thrash each
    // other's FEC decoder, and the symptom is unexplained link loss on
    // both. A stale acknowledgement must not read as agreement.
    let slots = vec![slot("aaaa", 1)];
    let confirmed = BTreeMap::from([("aaaa".into(), (7, 3u8))]);
    let got = decide_tick(&slots, 7, &confirmed);
    assert_eq!(
        got,
        vec![SlotAssignment {
            device_id: "aaaa".into(),
            fleet_id: 7,
            slot: 1
        }]
    );
}

#[test]
fn a_drone_that_acknowledged_another_fleet_is_told_this_one() {
    // The ground's fleet id changed (an operator moved it), or the drone
    // took its slot on the default fleet: the slot alone agreeing is not the
    // address agreeing, and a drone on another fleet hears nothing from here.
    let slots = vec![slot("aaaa", 1)];
    let confirmed = BTreeMap::from([("aaaa".into(), (1, 1u8))]);
    let got = decide_tick(&slots, 7, &confirmed);
    assert_eq!(
        got,
        vec![SlotAssignment {
            device_id: "aaaa".into(),
            fleet_id: 7,
            slot: 1
        }]
    );
}

#[test]
fn the_ground_s_fleet_id_is_read_as_its_radio_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(&cfg, "video:\n  wfb:\n    fleet_id: 7\n").unwrap();
    assert_eq!(ground_fleet_id(&cfg), Some(7));
    // An absent key is the radio's default fleet.
    std::fs::write(&cfg, "agent:\n  profile: ground_station\n").unwrap();
    assert_eq!(
        ground_fleet_id(&cfg),
        Some(ados_link_model::config::DEFAULT_FLEET_ID)
    );
    // The reserved 0 parks the ground's radio: there is no address to give.
    std::fs::write(&cfg, "video:\n  wfb:\n    fleet_id: 0\n").unwrap();
    assert_eq!(ground_fleet_id(&cfg), None);
}

#[tokio::test]
async fn the_provisional_uplink_carries_offers_only_to_a_waiting_drone() {
    let uplinks = Uplinks {
        fleet: test_drone::unheard_lane().await,
        provisional: Some(test_drone::unheard_lane().await),
    };
    // A ground on the default fleet reaches a waiting drone on its own uplink.
    assert_eq!(
        uplinks
            .lanes(ados_link_model::config::DEFAULT_FLEET_ID, true)
            .len(),
        1
    );
    // Off the default fleet: both for a drone heard waiting, the fleet's
    // alone for any other.
    let lanes = uplinks.lanes(7, true);
    assert_eq!(lanes.len(), 2);
    assert!(Arc::ptr_eq(&lanes[0], &uplinks.fleet));
    let lanes = uplinks.lanes(7, false);
    assert_eq!(lanes.len(), 1);
    assert!(Arc::ptr_eq(&lanes[0], &uplinks.fleet));
    let without = Uplinks {
        provisional: None,
        ..uplinks
    };
    assert_eq!(without.lanes(7, true).len(), 1);
}

/// A lane no drone answers on that counts every datagram sent on it.
async fn counting_lane() -> (Arc<AuxRpcProxy>, Arc<std::sync::atomic::AtomicUsize>) {
    let far_end = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = far_end.local_addr().unwrap().port();
    let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(("127.0.0.1", port)).await.unwrap();
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&sent);
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while far_end.recv_from(&mut buf).await.is_ok() {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let proxy = Arc::new(AuxRpcProxy::with_timeout(
        ados_protocol::aux_egress::AuxEgress::connected_for_test(sock),
        Duration::from_millis(300),
    ));
    (proxy, sent)
}

#[tokio::test]
async fn an_offline_registered_drone_never_causes_provisional_uplink_traffic() {
    // A registered drone that is off: unconfirmed and offered every tick, but
    // never heard waiting on the provisional lane, so nothing goes out on the
    // default fleet's ground link id, where a nearby drone paired to another
    // ground would read it as mis-keyed traffic.
    const OFFLINE: &str = "offline0drone";
    let (provisional, sent) = counting_lane().await;
    let uplinks = Uplinks {
        fleet: test_drone::unheard_lane().await,
        provisional: Some(provisional),
    };
    let slots = vec![slot_with_secret(OFFLINE, 2, test_drone::SECRET)];
    let mut reconciler = SlotReconciler::default();
    for _ in 0..2 {
        reconciler
            .tick(
                &uplinks,
                &slots,
                Some(7),
                &std::collections::BTreeSet::new(),
            )
            .await;
    }
    assert!(
        reconciler.confirmed.is_empty(),
        "it is still owed its address"
    );
    assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 0);

    // The same drone heard waiting there is offered on it.
    let waiting = std::collections::BTreeSet::from([OFFLINE.to_string()]);
    reconciler.tick(&uplinks, &slots, Some(7), &waiting).await;
    assert!(sent.load(std::sync::atomic::Ordering::SeqCst) > 0);
}

#[test]
fn only_peers_heard_on_the_provisional_lane_are_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let sidecar = dir.path().join("linked-peers.json");
    std::fs::write(
        &sidecar,
        r#"{"version":1,"wall_time_unix":100.0,"peers":[
            {"device_id":"waiting0drone","role":"drone","channel":149,"rssi_dbm":-50,"last_seen_unix":100.0,"slot":1,"provisional":true},
            {"device_id":"linked0drone","role":"drone","channel":149,"rssi_dbm":-50,"last_seen_unix":100.0,"slot":1},
            {"device_id":"stale0waiting","role":"drone","channel":149,"rssi_dbm":-50,"last_seen_unix":1.0,"slot":1,"provisional":true}
        ]}"#,
    )
    .unwrap();
    assert_eq!(
        uplinks::waiting_drones(&sidecar, 101.0),
        std::collections::BTreeSet::from(["waiting0drone".to_string()])
    );
    assert!(uplinks::waiting_drones(&dir.path().join("absent.json"), 101.0).is_empty());
}

#[tokio::test]
async fn an_address_reaches_a_drone_that_hears_only_the_provisional_uplink() {
    // The drone an auto-pair bind left on the default fleet: the ground's
    // own uplink is never answered, the provisional one is, and the delivery
    // carries the ground's fleet id beside the slot.
    const DRONE: &str = "provisional0a";
    let drone = test_drone::spawn(DRONE, Some(test_drone::SECRET)).await;
    let uplinks = Uplinks {
        fleet: test_drone::unheard_lane().await,
        provisional: Some(Arc::clone(&drone.proxy)),
    };
    let slots = vec![slot_with_secret(DRONE, 2, test_drone::SECRET)];
    let assignment = decide_tick(&slots, 7, &BTreeMap::new()).remove(0);
    deliver(uplinks.lanes(7, true), &slots, &assignment)
        .await
        .expect("answered on the provisional uplink");
    let seen = drone
        .seen
        .lock()
        .last()
        .cloned()
        .expect("the drone was called");
    assert_eq!(seen.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&seen.body).unwrap();
    assert_eq!(body["key"], "video.wfb.fleet_slot");
    assert_eq!(body["value"], 2);
    assert_eq!(body["fleet_id"], 7);

    // Asking after its relay secret reaches it the same way.
    let secret = SecretDelivery {
        device_id: DRONE.into(),
        secret: test_drone::SECRET.into(),
    };
    assert_eq!(
        deliver_secret(uplinks.lanes(7, true), &slots, &secret).await,
        Ok(SecretOutcome::Held)
    );

    // A ground on the default fleet does not use the provisional uplink, so
    // this drone (not on its fleet lane) is not reached and is retried.
    assert!(deliver(
        uplinks.lanes(ados_link_model::config::DEFAULT_FLEET_ID, true),
        &slots,
        &assignment
    )
    .await
    .is_err());
}

fn slot_with_secret(device_id: &str, slot: u8, secret: &str) -> FleetSlot {
    FleetSlot {
        slot,
        device_id: device_id.to_string(),
        paired_at_ms: 0,
        relay_secret: Some(secret.to_string()),
        ..Default::default()
    }
}

#[test]
fn a_drone_that_has_not_taken_the_secret_is_offered_it() {
    let slots = vec![slot_with_secret("aaaa", 1, "ff")];
    let got = decide_secret_tick(&slots, &Default::default());
    assert_eq!(
        got,
        vec![SecretDelivery {
            device_id: "aaaa".into(),
            secret: "ff".into()
        }]
    );
}

#[test]
fn a_credential_is_not_restated_forever() {
    // A reconciler that re-offers a secret on every tick is both a standing
    // airtime cost and a standing exposure, since the offer necessarily
    // travels unauthenticated.
    let slots = vec![slot_with_secret("aaaa", 1, "ff")];
    let acked = std::collections::BTreeSet::from(["aaaa".to_string()]);
    assert!(decide_secret_tick(&slots, &acked).is_empty());
}

/// After a restart of the station's service every drone is asked again. The
/// whole fleet hears that, so the secret must not be in it.
#[tokio::test]
async fn a_restart_puts_no_secret_on_the_air() {
    const DRONE: &str = "restart0drone";
    let drone = test_drone::spawn(DRONE, None).await;
    let uplinks = Uplinks {
        fleet: Arc::clone(&drone.proxy),
        provisional: None,
    };
    let slots = vec![slot_with_secret(DRONE, 2, test_drone::SECRET)];
    let nobody = std::collections::BTreeSet::new();
    // First contact: asked, offered sealed, then given its slot with a ticket.
    let mut first = SlotReconciler::default();
    first.tick(&uplinks, &slots, Some(7), &nobody).await;
    assert_eq!(relay_secret_state(DRONE), RelaySecretState::Held);
    assert!(first.confirmed.contains_key(DRONE), "it checks tickets now");
    let methods = |from: usize| -> Vec<_> {
        let seen = drone.seen.lock();
        seen[from..].iter().map(|s| (s.method, s.status)).collect()
    };
    assert_eq!(
        methods(0),
        [
            (RpcMethod::Get, 200),
            (RpcMethod::Post, 200),
            (RpcMethod::Put, 200)
        ]
    );
    // The service restarts: it asks, and offers nothing.
    let mut restarted = SlotReconciler::default();
    restarted.tick(&uplinks, &slots, Some(7), &nobody).await;
    assert_eq!(methods(3), [(RpcMethod::Get, 200), (RpcMethod::Put, 200)]);
    assert!(restarted.secret_acked.contains(DRONE));
    for seen in drone.seen.lock().iter() {
        let body = String::from_utf8_lossy(&seen.body);
        assert!(!body.contains(test_drone::SECRET), "{body}");
    }
}

#[tokio::test]
async fn a_drone_holding_another_stations_secret_is_offered_nothing() {
    const DRONE: &str = "foreign0drone";
    let drone = test_drone::spawn(DRONE, Some(test_drone::SECRET)).await;
    let ours = "11".repeat(32);
    let delivery = SecretDelivery {
        device_id: DRONE.into(),
        secret: ours.clone(),
    };
    let slots = [slot_with_secret(DRONE, 2, &ours)];
    let outcome = deliver_secret(vec![Arc::clone(&drone.proxy)], &slots, &delivery).await;
    assert_eq!(outcome, Ok(SecretOutcome::Conflict));
    assert_eq!(drone.seen.lock().len(), 1, "asked, not offered");
}

#[test]
fn a_registration_with_no_secret_is_skipped_not_sent_an_empty_one() {
    // The field is optional so an older registry loads; such an entry is
    // issued a secret when it is next allocated, not handed an empty string.
    let slots = vec![slot("aaaa", 1)];
    assert!(decide_secret_tick(&slots, &Default::default()).is_empty());
}

#[test]
fn a_departed_drone_is_not_offered_a_credential() {
    let acked = std::collections::BTreeSet::from(["ghost".to_string()]);
    assert!(decide_secret_tick(&[], &acked).is_empty());
}

#[test]
fn a_drone_that_left_the_fleet_is_not_chased() {
    // Only the registry decides who is in the fleet; a leftover
    // acknowledgement must not resurrect a departed drone.
    let confirmed = BTreeMap::from([("ghost".into(), (7, 7u8))]);
    assert!(decide_tick(&[], 7, &confirmed).is_empty());
}

#[test]
fn the_cadence_is_slow_enough_to_be_free_and_fast_enough_to_matter() {
    // A slot changes at pair time, so this only has to catch a drone that
    // was unreachable then — a per-boot event.
    assert!(SLOT_RECONCILE_INTERVAL >= Duration::from_secs(10));
    assert!(SLOT_RECONCILE_INTERVAL <= Duration::from_secs(120));
}

#[test]
fn a_station_offers_addresses_only_while_a_radio_runs() {
    use ados_protocol::radio_groups::{
        GroupState, RadioGroupStatus, RadioGroupsDoc, RADIO_GROUPS_FILE, RADIO_GROUPS_VERSION,
    };
    use std::time::SystemTime;
    let dir = tempfile::tempdir().unwrap();
    let now = SystemTime::now();
    let runs = || reconcile::radio_runs(dir.path(), now);
    assert!(!runs(), "no receive plane");
    let write = |states: &[GroupState]| {
        let doc = RadioGroupsDoc {
            groups: states
                .iter()
                .map(|state| RadioGroupStatus {
                    id: "g1".into(),
                    state: *state,
                    ..Default::default()
                })
                .collect(),
            v: RADIO_GROUPS_VERSION,
            ..Default::default()
        };
        let body = serde_json::to_vec(&doc).unwrap();
        std::fs::write(dir.path().join(RADIO_GROUPS_FILE), body).unwrap();
    };
    for (states, want) in [
        (&[][..], false),
        (&[GroupState::Starting], false),
        (&[GroupState::Down], false),
        // Ready with no drone on it yet: the one that is owed its address.
        (&[GroupState::Idle], true),
        (&[GroupState::Down, GroupState::Up], true),
    ] {
        write(states);
        assert_eq!(runs(), want, "{states:?}");
    }
    let later = now + Duration::from_secs(60);
    assert!(!reconcile::radio_runs(dir.path(), later), "it stopped");
}
