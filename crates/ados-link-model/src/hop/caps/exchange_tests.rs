use super::*;
use crate::hop::caps::{slot_clock_us, LocalCaps};

fn advert(who: &str, flags: u8, tsf_us: u64) -> RadioCaps {
    let local = LocalCaps {
        widths: 0b0_0100,
        ldpc: false,
        stbc: false,
        max_nss: 1,
        hop_us: 2_000,
    };
    let mut caps = RadioCaps::advertise(&local, device_id_hash(who), tsf_us);
    caps.flags = flags;
    caps
}

/// An exchange with its keyed hopper running, and a time on the slot clock.
fn keyed() -> (CapsExchange, Instant) {
    slot_clock_us();
    let x = CapsExchange::new("drone");
    x.enable_keyed();
    (x, Instant::now())
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn the_heard_flag_follows_a_fresh_keyed_peer() {
    let (x, t0) = keyed();
    assert_eq!(x.keyed_flags(t0), FLAG_KEYED_HOP);
    x.observe(advert("gs", 0, 1), t0);
    assert_eq!(x.keyed_flags(t0), FLAG_KEYED_HOP);
    x.observe(advert("gs", FLAG_KEYED_HOP, 2), t0);
    assert_eq!(x.keyed_flags(t0), KEYED_BOTH);
    assert_eq!(x.keyed_flags(t0 + CAPS_FRESH + ms(1)), FLAG_KEYED_HOP);
}

#[test]
fn an_end_whose_hopper_does_not_run_never_advertises_keyed_hopping() {
    slot_clock_us();
    let x = CapsExchange::new("drone");
    let t0 = Instant::now();
    x.observe(advert("gs", KEYED_BOTH, 1), t0);
    assert_eq!(x.keyed_flags(t0), 0);
    assert_eq!(x.keyed_ready_at(t0), None);
    assert_eq!(x.advert_interval(), CAPS_INTERVAL);
}

#[test]
fn readiness_needs_the_heard_flag_of_both_ends() {
    let (x, t0) = keyed();
    // A peer that never says it hears us does not make us ready.
    for n in 0..20 {
        let now = t0 + ms(100 * n);
        x.observe(advert("gs", FLAG_KEYED_HOP, 100_000 * n), now);
        x.keyed_flags(now);
        assert_eq!(x.keyed_ready_at(now), None);
    }
    let heard = t0 + ms(2_000);
    x.observe(advert("gs", KEYED_BOTH, 2_000_000), heard);
    assert_eq!(x.keyed_ready_at(heard), Some(heard));
    // Later adverts do not move it.
    x.observe(advert("gs", KEYED_BOTH, 2_100_000), t0 + ms(2_100));
    x.keyed_flags(t0 + ms(2_100));
    assert_eq!(x.keyed_ready_at(t0 + ms(2_100)), Some(heard));
}

#[test]
fn a_stale_or_deaf_peer_clears_readiness() {
    let ready = || {
        let (x, t0) = keyed();
        x.observe(advert("gs", KEYED_BOTH, 1_000_000), t0);
        x.keyed_flags(t0);
        assert_eq!(x.keyed_ready_at(t0), Some(t0));
        (x, t0)
    };
    let (x, t0) = ready();
    let gone = t0 + CAPS_FRESH + ms(1);
    assert_eq!(x.keyed_ready_at(gone), None);
    // Heard again: a new readiness, not the old one.
    x.observe(advert("gs", KEYED_BOTH, 7_000_000), gone);
    x.keyed_flags(gone);
    assert_eq!(x.keyed_ready_at(gone), Some(gone));

    let (x, t0) = ready();
    x.observe(advert("gs", FLAG_KEYED_HOP, 1_100_000), t0 + ms(100));
    assert_eq!(x.keyed_ready_at(t0 + ms(100)), None);

    // A restarted peer waits for its lead at home, so this end does too.
    let (x, t0) = ready();
    x.observe(advert("gs", KEYED_BOTH, 5), t0 + ms(100));
    assert_eq!(x.keyed_ready_at(t0 + ms(100)), Some(t0 + ms(100)));
}

#[test]
fn the_clock_offset_is_the_least_delayed_of_the_recent_samples() {
    let (x, t0) = keyed();
    let base = 50_000_000 + slot_clock_us_at(t0);
    let hear = |sent_ms: u64, delay_ms: u64| {
        let now = t0 + ms(sent_ms + delay_ms);
        x.observe(advert("gs", 0, base + sent_ms * 1_000), now);
        x.peer_clock_offset_us(now).unwrap()
    };
    assert_eq!(hear(0, 9), 50_000_000 - 9_000);
    assert_eq!(hear(100, 1), 50_000_000 - 1_000);
    // Seven later samples keep it, the eighth pushes it out.
    for n in 2..9 {
        assert_eq!(hear(100 * n, 6), 50_000_000 - 1_000);
    }
    assert_eq!(hear(900, 6), 50_000_000 - 6_000);
}

#[test]
fn a_clock_that_goes_backwards_starts_the_offset_over() {
    let (x, t0) = keyed();
    let local = slot_clock_us_at(t0);
    x.observe(advert("gs", 0, local + 90_000_000), t0);
    assert_eq!(x.peer_clock_offset_us(t0), Some(90_000_000));
    // The peer restarted: the old, larger offset must not win.
    let later = t0 + ms(100);
    x.observe(advert("gs", 0, 1_000), later);
    assert_eq!(
        x.peer_clock_offset_us(later),
        Some(1_000 - slot_clock_us_at(later) as i64)
    );
}

#[test]
fn adverts_repeat_quickly_until_hopping_starts() {
    let (x, _) = keyed();
    assert_eq!(x.advert_interval(), CAPS_SWITCH_INTERVAL);
    x.set_keyed_active(true);
    assert_eq!(x.advert_interval(), CAPS_INTERVAL);
}
