//! What a hostile neighbour on the hotspot tries, and what each attempt gets.

use ados_protocol::fleet_join::{E_ADDRESS_IN_USE, E_DRONE_IN_FLIGHT, E_DRONE_REGISTERED};

use super::*;

/// A card installed afresh, and just as well anyone with a join file who knows
/// the id of a drone.
#[test]
fn a_token_does_not_take_over_a_registered_drone() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    let before = b.registry();
    let mut stranger = request(1, &file.token);
    stranger.api_key = "ados_key_of_a_stranger".into();

    let connected = |id: &str| id == "drone-0001";
    let silent = |_: &str| false;
    let live: [&dyn Fn(&str) -> bool; 2] = [&connected, &silent];
    for live in live {
        for host in [21, 66] {
            let refusal = b.admit_while(host, &stranger, live, NOW_MS).unwrap_err();
            assert_eq!(refusal.status().as_u16(), 409);
            let body = refusal.body();
            assert_eq!(body.error, E_DRONE_REGISTERED);
            assert!(
                body.detail.contains("ados fleet remove drone-0001 --force"),
                "{}",
                body.detail
            );
            assert!(!body.detail.contains("new join file"), "{}", body.detail);
        }
    }
    assert_eq!(b.registry(), before);

    // What the refusal says is all it takes, with no second use.
    assert!(b.remove("drone-0001"));
    assert_eq!(b.admit_at(66, &stranger, NOW_MS).unwrap().slot, 1);
    assert_eq!(b.view().uses, 1);
}

#[test]
fn a_fresh_card_with_an_old_file_is_told_everything_at_once() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    let mut again = request(1, &file.token);
    again.api_key = "ados_key_after_a_reflash".into();
    let late = NOW_MS + 24 * HOUR_MS;
    let detail = b.admit_at(21, &again, late).unwrap_err().body().detail;
    assert!(detail.contains("ados fleet remove") && detail.contains("new join file"));
}

/// A drone bound over the radio, in flight and out of the hotspot's reach.
#[test]
fn a_radio_drone_is_taken_only_with_its_relay_secret() {
    let b = bench();
    let file = b.mint(24);
    let mut registry = FleetRegistry::default();
    registry.allocate("drone-0001").unwrap();
    let secret = registry.slots().next().unwrap().relay_secret.clone();
    let secret = secret.expect("a slot is issued with one");
    registry.persist(b.desk.registry_path()).unwrap();

    let (code, _) = b.exchange(21, &file, |_| request(1, &file.token), NOW_MS);
    assert_eq!(code, 409);
    let wrong = |c: &str| JoinRequest {
        relay_proof: Some(relay_proof("guessed", &key_of(&file), c)),
        ..request(1, &file.token)
    };
    assert_eq!(b.exchange(21, &file, wrong, NOW_MS).0, 409);
    assert_eq!(b.registry(), registry);

    // Its own secret does, without any token, but not while it may fly: whoever
    // answered next would be sent the commands of the aircraft in the air.
    let right = |c: &str| JoinRequest {
        relay_proof: Some(relay_proof(&secret, &key_of(&file), c)),
        ..request(1, "")
    };
    b.flying.set(true);
    let (code, reply) = b.exchange(21, &file, right, NOW_MS);
    assert!(
        matches!(reply, JoinReply::Refused(r) if r.error == E_DRONE_IN_FLIGHT),
        "{code}"
    );
    assert_eq!(b.registry(), registry);
    b.flying.set(false);
    let (code, reply) = b.exchange(21, &file, right, NOW_MS);
    assert!(
        matches!(reply, JoinReply::Admitted(a) if a.slot == 1),
        "{code}"
    );
}

/// The secret crossed the radio, which every drone of the fleet hears. Whoever
/// knows it gets nothing of a drone that has registered a key.
#[test]
fn an_overheard_relay_secret_does_not_take_a_drone_that_joined() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    let before = b.registry();
    let secret = before.slots().next().unwrap().relay_secret.clone().unwrap();
    // From another address and from its own, while it is silent.
    for host in [66, 21] {
        let stranger = |c: &str| JoinRequest {
            api_key: "ados_key_of_a_stranger".into(),
            relay_proof: Some(relay_proof(&secret, &key_of(&file), c)),
            ..request(1, &file.token)
        };
        let (code, reply) = b.exchange(host, &file, stranger, NOW_MS);
        assert!(
            matches!(reply, JoinReply::Refused(r) if r.error == E_DRONE_REGISTERED),
            "{code}"
        );
    }
    assert_eq!(b.registry(), before);
}

#[test]
fn nobody_gets_the_address_of_a_connected_drone() {
    let b = bench();
    let file = b.mint(24);
    b.admit_at(21, &request(1, &file.token), NOW_MS).unwrap();
    b.admit_at(22, &request(2, &file.token), NOW_MS).unwrap();
    let before = b.registry();
    let connected = |id: &str| id == "drone-0001";
    // Neither a new drone nor another member.
    for n in [2, 3] {
        let outcome = b.admit_while(21, &request(n, &file.token), &connected, NOW_MS);
        assert_eq!(refused(outcome), (409, E_ADDRESS_IN_USE.into()));
    }
    assert_eq!(b.registry(), before, "nothing was cleared");
    // Once it is silent its lease ran out, and the address is another's.
    b.admit_at(21, &request(3, &file.token), NOW_MS).unwrap();
    assert_eq!(b.addr_of("drone-0001"), None);
}

#[test]
fn only_a_client_of_this_hotspot_is_heard() {
    let b = bench();
    let file = b.mint(24);
    let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
    let (message, _) = seal_request(&key_of(&file), "0", &request(1, &file.token)).unwrap();
    for (peer, local) in [
        // Another network, a tunnel on this box, and the trusted socket.
        (ip("192.168.1.50"), ip("192.168.4.1")),
        (ip("127.0.0.1"), ip("127.0.0.1")),
        (None, None),
        // A LAN that shares the hotspot's numbering.
        (ip("192.168.4.21"), ip("192.168.4.77")),
        (ip("192.168.4.1"), ip("192.168.4.1")),
    ] {
        let from = format!("{peer:?} on {local:?}");
        let given = b.desk.challenge(peer, local, NOW_MS);
        assert_eq!(given, Err(Refusal::NotOnFleetNetwork), "{from}");
        let answer = b
            .desk
            .answer(peer, local, &message, &|_| false, &|_| false, NOW_MS);
        assert_eq!(answer, Err(Refusal::NotOnFleetNetwork), "{from}");
    }
    let mapped = b
        .desk
        .challenge(ip("::ffff:192.168.4.21"), ip("::ffff:192.168.4.1"), NOW_MS);
    assert!(mapped.is_ok(), "an IPv4 client of a dual-stack listener");
}

#[test]
fn a_guesser_is_shut_out_and_nobody_else_is() {
    let b = bench();
    let file = b.mint(24);
    let guess = |_: &str| request(9, &"0".repeat(64));
    let mut codes: Vec<u16> = (0..60)
        .map(|_| b.exchange(66, &file, guess, NOW_MS).0)
        .collect();
    codes.dedup();
    assert_eq!(codes, [401, 429]);
    // The right token does not help it any more this minute.
    let right = |_: &str| request(9, &file.token);
    assert_eq!(b.exchange(66, &file, right, NOW_MS).0, 429);
    let other = |_: &str| request(1, &file.token);
    assert_eq!(b.exchange(21, &file, other, NOW_MS).0, 200);
}

#[test]
fn a_recorded_join_neither_undoes_a_removal_nor_moves_an_address() {
    let b = bench();
    let file = b.mint(24);
    let at = |host| Some(IpAddr::from(Ipv4Addr::new(192, 168, 4, host)));
    let local = Some(GS.into());
    let play = |from, message: &SealedJoin, now| {
        b.desk
            .answer(at(from), local, message, &|_| false, &|_| false, now)
            .map(|(status, _)| status.as_u16())
    };
    let ask = |host| b.desk.challenge(at(host), local, NOW_MS).unwrap().challenge;
    let sealed = |challenge: &str| {
        let request = JoinRequest {
            addr: Ipv4Addr::new(192, 168, 4, 21),
            ..request(1, &file.token)
        };
        seal_request(&key_of(&file), challenge, &request).unwrap().0
    };

    let recorded = sealed(&ask(21));
    assert_eq!(play(21, &recorded, NOW_MS), Ok(200));
    assert!(b.remove("drone-0001"));
    assert_eq!(play(21, &recorded, NOW_MS), Err(Refusal::Challenge));
    // Not under a challenge of the listener's own either.
    ask(21);
    assert_eq!(play(21, &recorded, NOW_MS), Err(Refusal::Seal));

    // Kept from the station and passed on from another address.
    let held_back = sealed(&ask(66));
    assert_eq!(play(66, &held_back, NOW_MS), Ok(401));
    // Too late, and spent by the attempt.
    let late = sealed(&ask(21));
    let after = NOW_MS + 60_000;
    assert_eq!(play(21, &late, after), Err(Refusal::Challenge));
    assert_eq!(play(21, &late, NOW_MS), Err(Refusal::Challenge));
    assert!(b.registry().is_empty());
}

#[test]
fn a_join_for_another_station_is_not_read() {
    let (b, other) = (bench(), bench());
    let (ours, theirs) = (b.mint(24), other.mint(24));
    assert_ne!(ours.gs_key, theirs.gs_key);
    let asked = |_: &str| request(1, &ours.token);
    assert_eq!(b.exchange(21, &theirs, asked, NOW_MS).0, 401);
    assert!(b.registry().is_empty());
    // One station keeps one key, however many files it makes.
    assert_eq!(b.mint(24).gs_key, ours.gs_key);
}

#[test]
fn an_invite_or_a_drone_makes_the_station_key_that_ends_the_first_boot_trust() {
    let b = bench();
    let key = b.dir.path().join("secrets/station.key");
    b.desk.guard_hotspot().unwrap();
    assert!(!key.exists(), "a fresh station stays reachable");

    let mut registry = FleetRegistry::default();
    registry.allocate("drone-0001").unwrap();
    registry.persist(b.desk.registry_path()).unwrap();
    b.desk.guard_hotspot().unwrap();
    assert!(key.exists(), "a drone bound over the radio");
    assert!(b.remove("drone-0001"));
    b.desk.guard_hotspot().unwrap();
    assert!(key.exists(), "for good");

    let invited = bench();
    invited.mint(1);
    assert!(invited.dir.path().join("secrets/station.key").exists());
}
