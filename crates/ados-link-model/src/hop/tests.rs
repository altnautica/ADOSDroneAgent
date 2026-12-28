use super::*;

fn test_key() -> [u8; 32] {
    derive_pair_key(None)
}

#[test]
fn hop_announce_is_51_bytes() {
    let pkt = build_hop_announce(12345678, 149, HopTrigger::Periodic, &test_key());
    assert_eq!(pkt.len(), 51);
}

#[test]
fn hop_announce_magic_and_version() {
    let pkt = build_hop_announce(0, 36, HopTrigger::Reactive, &test_key());
    assert_eq!(&pkt[0..8], b"AD05HOP1");
    assert_eq!(pkt[8], 3); // version
    assert_eq!(pkt[17], 36); // channel
    assert_eq!(pkt[18], 1); // reactive trigger
}

#[test]
fn hop_announce_verifies_with_same_key() {
    let key = test_key();
    let epoch = 999_000u64;
    let pkt = build_hop_announce(epoch, 149, HopTrigger::Periodic, &key);
    assert!(verify_hop_packet(&pkt, &key));
}

#[test]
fn hop_announce_fails_with_wrong_key() {
    let key = test_key();
    let other_key = derive_pair_key(Some(&[0xABu8; 64]));
    let pkt = build_hop_announce(0, 149, HopTrigger::Periodic, &key);
    assert!(!verify_hop_packet(&pkt, &other_key));
}

#[test]
fn hop_announce_delay_is_big_endian() {
    let delay: u64 = 0x0102_0304_0506_0708;
    let pkt = build_hop_announce(delay, 0, HopTrigger::Periodic, &test_key());
    assert_eq!(
        &pkt[9..17],
        &[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]
    );
    assert_eq!(hop_announce_delay_ms(&pkt), Some(delay));
    assert_eq!(hop_announce_delay_ms(&pkt[..8]), None);
}

#[test]
fn a_wall_clock_epoch_announce_is_refused() {
    // The previous version put a wall-clock epoch in the same bytes. Read
    // as a delay it would be decades; it must not verify at all.
    let key = test_key();
    let mut pkt = build_hop_announce(500, 149, HopTrigger::Periodic, &key);
    pkt[8] = 2;
    let sig = sign(&pkt[0..19], &key);
    pkt[19..51].copy_from_slice(&sig);
    assert!(!verify_hop_packet(&pkt, &key));
    assert_eq!(parse_hop_announce(&pkt, &key), None);
}

#[test]
fn the_announced_delay_counts_down_to_one_deadline() {
    let start = Instant::now();
    let deadline = start + HOP_COUNTDOWN;
    assert_eq!(delay_until_ms(deadline, start), 3000);
    assert_eq!(
        delay_until_ms(deadline, start + Duration::from_millis(700)),
        2300
    );
    assert_eq!(
        delay_until_ms(deadline, deadline + Duration::from_secs(1)),
        0
    );
}

#[test]
fn an_unreadable_key_yields_no_pair_key_but_an_absent_one_cold_starts() {
    assert_eq!(
        pair_key_for(&SharedKey::Absent),
        Some(derive_pair_key(None))
    );
    assert_eq!(
        pair_key_for(&SharedKey::Bound([3u8; 64])),
        Some(derive_pair_key(Some(&[3u8; 64])))
    );
    assert_eq!(pair_key_for(&SharedKey::Unavailable("io".into())), None);
    assert_eq!(
        key_status(&SharedKey::Unavailable("io".into())),
        "key_unavailable"
    );
}

#[test]
fn presence_beacon_is_68_bytes() {
    let pkt = build_presence_beacon("abc-123", true, 149, -48, 0, &test_key());
    assert_eq!(pkt.len(), 68);
}

#[test]
fn presence_beacon_magic_and_role() {
    let pkt = build_presence_beacon("dev1", true, 149, -60, 0, &test_key());
    assert_eq!(&pkt[0..8], b"AD05PRES");
    assert_eq!(pkt[8], 1); // version
    assert_eq!(pkt[25], 0x01); // drone role
    assert_eq!(pkt[26], 149); // channel
}

#[test]
fn presence_beacon_device_id_zero_padded() {
    let pkt = build_presence_beacon("x", false, 0, 0, 0, &test_key());
    assert_eq!(pkt[9], b'x');
    assert_eq!(pkt[10], 0); // zero-padded
}

#[test]
fn cold_start_key_is_deterministic() {
    let k1 = derive_pair_key(None);
    let k2 = derive_pair_key(None);
    assert_eq!(k1, k2);
}

#[test]
fn bound_key_differs_from_cold_start() {
    let cold = derive_pair_key(None);
    let bound = derive_pair_key(Some(&[0u8; 64]));
    assert_ne!(cold, bound);
}

#[test]
fn hop_announce_roundtrip_constants() {
    assert_eq!(hop_announce_rounds(), 30);
    assert_eq!(hop_announce_interval(), Duration::from_millis(100));
}

#[test]
fn presence_beacon_round_trips_through_parse() {
    let key = test_key();
    let pkt = build_presence_beacon("drone-abc123", true, 149, -52, 12345, &key);
    let p = parse_presence_beacon(&pkt, &key).expect("valid beacon parses");
    assert_eq!(p.device_id, "drone-abc123");
    assert_eq!(p.role, "drone");
    assert_eq!(p.channel, 149);
    assert_eq!(p.rssi_dbm, -52);
    assert!(!p.hopping_off, "an odd signal level is no flag");
    let odd = build_presence_beacon("drone-abc123", true, 149, -51, 1, &key);
    assert!(!parse_presence_beacon(&odd, &key).unwrap().hopping_off);
}

#[test]
fn a_ground_beacon_says_whether_the_station_hops() {
    let key = test_key();
    let hops = build_ground_beacon("gs-1", 149, false, 7, &key);
    let plain = build_presence_beacon("gs-1", false, 149, 0, 7, &key);
    assert_eq!(hops, plain, "a station that hops sends what it always did");
    assert!(!parse_presence_beacon(&hops, &key).unwrap().hopping_off);
    let fixed = build_ground_beacon("gs-1", 149, true, 7, &key);
    let peer = parse_presence_beacon(&fixed, &key).unwrap();
    assert!(peer.hopping_off);
    assert_eq!(peer.rssi_dbm, 0);
}

#[test]
fn presence_beacon_rejects_wrong_key() {
    let key = test_key();
    let other = derive_pair_key(Some(&[9u8; 64]));
    let pkt = build_presence_beacon("x", true, 149, -40, 0, &key);
    assert!(parse_presence_beacon(&pkt, &other).is_none());
}

#[test]
fn hop_ack_parse_returns_target_channel() {
    let key = test_key();
    let pkt = build_hop_announce(0, 157, HopTrigger::Periodic, &key);
    assert_eq!(parse_hop_ack(&pkt, &key), Some(157));
    let other = derive_pair_key(Some(&[1u8; 64]));
    assert_eq!(parse_hop_ack(&pkt, &other), None);
}

#[test]
fn hop_announce_parse_returns_channel_and_trigger() {
    let key = test_key();
    // Periodic trigger byte → "periodic" label.
    let periodic = build_hop_announce(0, 153, HopTrigger::Periodic, &key);
    assert_eq!(parse_hop_announce(&periodic, &key), Some((153, "periodic")));
    // Reactive trigger byte → "reactive" label.
    let reactive = build_hop_announce(0, 161, HopTrigger::Reactive, &key);
    assert_eq!(parse_hop_announce(&reactive, &key), Some((161, "reactive")));
    // Manual (operator-initiated) trigger byte → "manual" label, so the GS
    // records the coordinated follow honestly rather than as "periodic".
    let manual = build_hop_announce(0, 153, HopTrigger::Manual, &key);
    assert_eq!(parse_hop_announce(&manual, &key), Some((153, "manual")));
    // Wrong key → no parse.
    let other = derive_pair_key(Some(&[2u8; 64]));
    assert_eq!(parse_hop_announce(&periodic, &other), None);
    // A 68-byte PresenceBeacon must not parse as a HopAnnounce (length gate).
    let presence = build_presence_beacon("d1", true, 149, -50, 0, &key);
    assert_eq!(parse_hop_announce(&presence, &key), None);
}
