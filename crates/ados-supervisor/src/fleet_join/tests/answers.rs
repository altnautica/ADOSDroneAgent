//! What the drone believes of an answer, and what it does with the radio key and
//! the slot in it.

use ados_link_model::join_seal::relay_proof;

use super::*;

/// Everyone holds the passphrase, so anyone can sit at the ground station's
/// address or change what passes by.
#[tokio::test]
async fn nobody_else_can_answer_for_the_ground_station() {
    let b = bench().await;
    let file = b.join_file("ground-0001");
    file.store(&b.paths.pending).unwrap();
    let stranger = StationKey::load_or_create(&b.dir.path().join("stranger.key")).unwrap();
    let theirs = {
        let request = JoinRequest {
            device_id: "drone-00ab".into(),
            name: "x".into(),
            addr: GS,
            api_key: String::new(),
            token: String::new(),
            registered_key: None,
            relay_proof: None,
        };
        let made = ados_link_model::join_seal::seal_request(stranger.public(), "", &request);
        let (_, answer) = made.unwrap();
        serde_json::to_string(&answer.seal(&admitted(Some(9)))).unwrap()
    };
    for (code, text) in [
        (200, theirs),
        (200, serde_json::to_string(&admitted(Some(9))).unwrap()),
        (
            401,
            r#"{"error":"E_X","detail":"Paste this into a shell."}"#.into(),
        ),
    ] {
        *b.says.lock().unwrap() = Says::Plain(code, text);
        let status = b.joiner().step().await.unwrap();
        assert_eq!(status.state, JoinState::Refused);
        let reason = status.reason.unwrap();
        assert!(reason.contains("does not answer like"), "{reason}");
    }
    assert!(b.paths.pending.exists() && !b.pairing().paired);
    assert!(b.machine().radios.is_empty());

    // A file of another station: this one cannot read the join, and says so.
    b.answers(admitted(None));
    let other = JoinFile {
        gs_key: hex::encode(stranger.public()),
        ..file.clone()
    };
    other.store(&b.paths.pending).unwrap();
    let status = b.joiner().step().await.unwrap();
    assert!(status.reason.unwrap().contains("new join file"));
    assert_eq!(b.asked(), 0);

    file.store(&b.paths.pending).unwrap();
    assert_eq!(b.joiner().step().await.unwrap().state, JoinState::Joined);
}

#[tokio::test]
async fn a_radio_drone_proves_its_relay_secret_without_telling_it() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    std::fs::write(&b.paths.relay_secret, "the-relay-secret\n").unwrap();
    b.joiner().step().await;
    let proof = relay_proof("the-relay-secret", b.gs.public(), CHALLENGE);
    assert_eq!(b.last_asked().relay_proof, Some(proof));
}

/// `ados-control` clears the membership when the ground station removes the
/// drone, which may happen while the radio still waits for its adapter.
#[tokio::test]
async fn a_radio_key_still_waiting_is_dropped_with_the_fleet() {
    let b = bench().await;
    b.answers(admitted(Some(1)));
    b.machine().radio_waits = true;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    assert_eq!(b.machine().radios.len(), 1);
    std::fs::remove_file(&b.paths.membership).unwrap();
    b.machine().radio_waits = false;
    assert_eq!(joiner.step().await, None);
    assert_eq!(b.machine().radios.len(), 1, "not offered again");
}

#[tokio::test]
async fn the_system_id_follows_the_slot_unless_the_operator_said_no() {
    let key = "mavlink.adopt_slot_system_id";
    let written = |b: &Bench| {
        let machine = b.machine();
        let of_key = machine.config.iter().filter(|(k, _)| k == key);
        of_key.map(|(_, v)| v.clone()).collect::<Vec<_>>()
    };
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.joiner().step().await;
    assert_eq!(written(&b), [serde_json::Value::Bool(true)]);

    let b = bench().await;
    let chosen = "mavlink:\n  adopt_slot_system_id: false\n";
    std::fs::write(&b.paths.config, chosen).unwrap();
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    assert_eq!(b.joiner().step().await.unwrap().state, JoinState::Joined);
    assert!(written(&b).is_empty());
}

#[tokio::test]
async fn the_radio_key_comes_with_the_slot_and_never_holds_up_the_join() {
    let b = bench().await;
    b.answers(admitted(Some(1)));
    b.machine().radio_waits = true;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    assert_eq!(joiner.step().await.unwrap().state, JoinState::Joined);
    assert_eq!(b.machine().radios, [(3, 7, Some([1; 64]))]);

    b.machine().radio_waits = false;
    joiner.step().await;
    joiner.step().await;
    assert_eq!(b.machine().radios.len(), 2, "offered until it was taken");
    assert_eq!(b.asked(), 1);
}

#[tokio::test]
async fn a_drone_on_the_network_follows_a_replaced_radio_key() {
    let b = bench().await;
    b.answers(admitted(Some(1)));
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    b.answers(admitted(Some(2)));
    joiner.registered_at = Instant::now().checked_sub(REFRESH).unwrap();
    joiner.step().await;
    joiner.step().await;
    assert_eq!(b.asked(), 2);
    let keys: Vec<_> = b.machine().radios.iter().map(|r| r.2).collect();
    assert_eq!(keys, [Some([1; 64]), Some([2; 64])]);
}

/// The operator removes the drone while its join is still installing the radio.
/// `ados-control` drops the fleet under the pairing's lock.
#[tokio::test]
async fn a_removal_waits_for_the_join_and_then_nothing_is_written_back() {
    let b = bench().await;
    b.answers(admitted(Some(1)));
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let both = Arc::new(tokio::sync::Barrier::new(2));
    b.machine().installing = Some(Arc::clone(&both));
    let mut joiner = b.joiner();
    let joining = tokio::spawn(async move {
        let joined = joiner.step().await;
        (joiner, joined)
    });
    both.wait().await;
    let paths = b.paths.clone();
    let removal = tokio::spawn(async move {
        let _lock = pairing_store::lock_writers(&paths.pairing).await.unwrap();
        // All of the join is there to be dropped.
        assert!(paths.membership.exists() && paths.key.exists());
        for path in [&paths.membership, &paths.key] {
            std::fs::remove_file(path).unwrap();
        }
        std::fs::write(&paths.pairing, "{}").unwrap();
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!removal.is_finished(), "it waits for the join");
    b.machine().installing = None;
    both.wait().await;
    let (mut joiner, joined) = joining.await.unwrap();
    assert_eq!(joined.unwrap().state, JoinState::Joined);
    removal.await.unwrap();

    let written = b.machine().config.len();
    assert_eq!(joiner.step().await, None);
    assert!(!b.pairing().paired && !b.paths.membership.exists());
    assert_eq!((b.machine().radios.len(), b.asked()), (1, 1));
    assert_eq!(b.machine().config.len(), written);
}

/// The same at a refresh: the removal has the lock first.
#[tokio::test]
async fn a_refresh_that_comes_after_a_removal_asks_and_writes_nothing() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    joiner.registered_at = Instant::now().checked_sub(REFRESH).unwrap();
    let removal = pairing_store::lock_writers(&b.paths.pairing).await.unwrap();
    let refresh = tokio::spawn(async move { joiner.step().await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.asked(), 1, "it waits");
    std::fs::remove_file(&b.paths.membership).unwrap();
    std::fs::write(&b.paths.pairing, "{}").unwrap();
    drop(removal);
    assert_eq!(refresh.await.unwrap(), None);
    assert_eq!(b.asked(), 1);
    assert!(!b.pairing().paired && !b.paths.membership.exists());
}

/// `ados-control` writes the ground station's new address under the same lock.
#[tokio::test]
async fn a_refresh_keeps_the_new_address_of_the_ground_station() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    joiner.registered_at = Instant::now().checked_sub(REFRESH).unwrap();
    let change = pairing_store::lock_writers(&b.paths.pairing).await.unwrap();
    let refresh = tokio::spawn(async move {
        let status = joiner.step().await;
        (joiner, status)
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let moved = FleetMembership {
        gs_addr: Ipv4Addr::new(192, 168, 4, 2),
        ..FleetMembership::load(&b.paths.membership).unwrap()
    };
    moved.store(&b.paths.membership).unwrap();
    drop(change);
    let (mut joiner, status) = refresh.await.unwrap();
    assert_eq!(status.unwrap().state, JoinState::Joined);
    assert_eq!(b.asked(), 1);
    joiner.step().await;
    assert_eq!(b.asked(), 2);
    assert_eq!(FleetMembership::load(&b.paths.membership), Some(moved));
}

/// While the link was down the ground station may have given the address to
/// another drone.
#[tokio::test]
async fn a_drone_back_on_the_same_address_registers_again_at_once() {
    let b = bench().await;
    b.machine().link = Some(1);
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    joiner.step().await;
    assert_eq!(b.asked(), 1);
    // Lost and back between two looks.
    b.machine().link = Some(3);
    joiner.step().await;
    joiner.step().await;
    assert_eq!(b.asked(), 2);
    // Gone for a while, on a node whose link cannot be counted.
    let addr = b.machine().addr.take();
    joiner.step().await;
    b.machine().addr = addr;
    joiner.step().await;
    joiner.step().await;
    assert_eq!(b.asked(), 3);
}

/// Bound over the radio to one ground station, it joins another that has none.
#[tokio::test]
async fn a_radio_on_another_stations_fleet_keeps_its_slot() {
    let b = bench().await;
    let bound = "video:\n  wfb:\n    fleet_slot: 7\n    paired_with_device_id: ground-0002\n";
    std::fs::write(&b.paths.config, bound).unwrap();
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let status = b.joiner().step().await.unwrap();
    assert_eq!((status.state, status.slot), (JoinState::Joined, Some(3)));
    let slot_writes = |b: &Bench| {
        let machine = b.machine();
        let of_slot = machine.config.iter().filter(|(k, _)| k.contains("slot"));
        of_slot.count()
    };
    assert_eq!(slot_writes(&b), 0);

    // One that brings its own radio setup takes the drone over whole.
    b.answers(admitted(Some(1)));
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.joiner().step().await;
    assert!(slot_writes(&b) > 0);
}

#[tokio::test]
async fn an_armed_drone_moves_to_its_radio_later() {
    let b = bench().await;
    b.machine().may_move = false;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    b.machine().may_move = true;
    joiner.step().await;
    joiner.step().await;
    assert_eq!(b.machine().settled.len(), 2, "asked until it moved");
    drop(b.dir);
}

#[tokio::test]
async fn a_slot_no_drone_can_fly_on_changes_nothing() {
    let b = bench().await;
    b.answers(JoinReply::Admitted(JoinAnswer {
        slot: 0,
        bssid: None,
        radio: None,
    }));
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let status = b.joiner().step().await.unwrap();
    assert_eq!(status.state, JoinState::Joining);
    assert!(b.paths.pending.exists() && !b.pairing().paired);
}
