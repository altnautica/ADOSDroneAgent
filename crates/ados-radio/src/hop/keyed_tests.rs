use super::*;

#[test]
fn siphash_matches_the_reference_vector() {
    // Key 00..0f, message 00..0e: the SipHash paper's published output.
    let key: [u8; 16] = core::array::from_fn(|i| i as u8);
    let msg: Vec<u8> = (0..15).collect();
    assert_eq!(siphash24(&key, &msg), 0xa129_ca61_49be_45e5);
    assert_eq!(siphash24(&key, &[]), 0x726f_db47_dd0e_0e31);
}

fn schedule(pair: u8) -> KeyedSchedule {
    KeyedSchedule::new(
        schedule_key(&[pair; 32]),
        &[165, 149, 157, 153, 161, 149],
        20,
    )
    .unwrap()
}

#[test]
fn every_round_visits_each_channel_once() {
    let s = schedule(1);
    assert_eq!(s.channels(), &[149, 153, 157, 161, 165]);
    for round in 0..50 {
        let mut order = s.round_order(round);
        order.sort_unstable();
        assert_eq!(order, s.channels());
    }
}

#[test]
fn both_ends_draw_the_same_order_and_another_key_draws_another() {
    let (a, b) = (schedule(1), schedule(1));
    let walk = |s: &KeyedSchedule| (0..100).map(|slot| s.channel(slot)).collect::<Vec<_>>();
    assert_eq!(walk(&a), walk(&b));
    assert_ne!(walk(&a), walk(&schedule(2)));
    // The order changes between rounds rather than repeating one permutation.
    assert!((1..20).any(|r| a.round_order(r) != a.round_order(0)));
}

#[test]
fn slots_follow_the_clock() {
    let s = schedule(1);
    assert_eq!(s.slot_us(), 20_000);
    assert_eq!(s.slot_at(39_999), 1);
    assert_eq!(s.slot_at(40_000), 2);
    assert_eq!(s.until_next_slot(40_000), 20_000);
    assert_eq!(s.until_next_slot(45_000), 15_000);
}

#[test]
fn a_set_too_small_does_not_hop_and_slots_are_clamped() {
    assert!(KeyedSchedule::new([0; 16], &[149, 149], 20).is_none());
    let s = KeyedSchedule::new([0; 16], &[149, 153], 1).unwrap();
    assert_eq!(s.slot_us(), u64::from(SLOT_MS_MIN) * 1_000);
}
