use std::time::{Duration, Instant};

use super::*;
use crate::hop::caps::{device_id_hash, RadioCaps};

fn caps(widths: u8) -> LocalCaps {
    LocalCaps {
        widths,
        ldpc: true,
        stbc: false,
        max_nss: 1,
        hop_us: 2_000,
    }
}

const ALL: u8 = 0b0_1111;

fn advert(local: &LocalCaps, who: &str) -> RadioCaps {
    RadioCaps::advertise(local, device_id_hash(who), 0)
}

#[test]
fn the_switch_lands_on_a_slot_boundary_at_least_half_a_second_out() {
    let now = Instant::now();
    assert_eq!(switch_instant(now, 0), now + Duration::from_millis(500));
    assert_eq!(switch_instant(now, 1), now + Duration::from_micros(519_999));
    assert_eq!(
        switch_instant(now, 20_000),
        now + Duration::from_millis(500)
    );
}

#[test]
fn drone_and_ground_switch_together_after_the_echo() {
    let t0 = Instant::now();
    let local = caps(ALL);
    let mut drone = WidthLeader::new(40);
    let mut ground = WidthFollower::default();
    let gs_plain = advert(&local, "gs");

    // The drone hears the ground and announces the switch.
    assert_eq!(drone.step(t0, 0, &local, Some(&gs_plain)), None);
    let announce = drone.advert(advert(&local, "drone"));
    assert_eq!(announce.pending_width(), Some(40));
    assert_eq!(drone.wait(t0), Duration::from_millis(100));

    // The ground echoes; its first echo fixes its instant on the drone clock.
    let t1 = t0 + Duration::from_millis(100);
    assert_eq!(ground.step(t1, &local, Some(&announce)), None);
    let echo = ground.advert(gs_plain);
    assert_eq!(echo.pending_width(), Some(40));
    ground.sent(t1, 100_000);

    // The drone hears the echo at the same moment.
    assert_eq!(drone.step(t1, 100_000, &local, Some(&echo)), None);
    let at = t1 + Duration::from_millis(500);
    // Both waits end on the switch instant, not a full interval later.
    for (ms, wait) in [(100, 100), (30, 30), (0, 0)] {
        let before = at - Duration::from_millis(ms);
        assert_eq!(drone.wait(before), Duration::from_millis(wait));
        assert_eq!(ground.wait(before), Duration::from_millis(wait));
    }
    assert_eq!(
        drone.step(at - Duration::from_millis(1), 599_000, &local, Some(&echo)),
        None
    );
    assert_eq!(drone.step(at, 600_000, &local, Some(&echo)), Some(40));
    assert_eq!(
        ground.step(at, &local, Some(&drone.advert(advert(&local, "drone")))),
        Some(40)
    );
    assert_eq!((drone.active(), ground.active()), (40, 40));
    assert_eq!(drone.wait(at), Duration::from_secs(1));
    assert_eq!(ground.advert(gs_plain).pending_width(), None);
}

#[test]
fn an_unanswered_switch_stays_on_the_old_width_and_retries_later() {
    let t0 = Instant::now();
    let local = caps(ALL);
    let silent_gs = advert(&local, "gs");
    let mut drone = WidthLeader::new(40);
    drone.step(t0, 0, &local, Some(&silent_gs));
    assert!(drone.advert(silent_gs).pending_width().is_some());
    assert_eq!(
        drone.step(t0 + SWITCH_ECHO_TIMEOUT, 0, &local, Some(&silent_gs)),
        None
    );
    assert_eq!(drone.advert(silent_gs).pending_width(), None);
    assert_eq!(drone.active(), 20);
    drone.step(t0 + Duration::from_secs(5), 0, &local, Some(&silent_gs));
    assert_eq!(drone.advert(silent_gs).pending_width(), None);
    drone.step(
        t0 + SWITCH_ECHO_TIMEOUT + SWITCH_RETRY,
        0,
        &local,
        Some(&silent_gs),
    );
    assert_eq!(drone.advert(silent_gs).pending_width(), Some(40));
}

#[test]
fn a_width_the_peer_lacks_is_never_proposed() {
    let t0 = Instant::now();
    let narrow_gs = advert(&caps(0b0_0111), "gs");
    let mut drone = WidthLeader::new(40);
    drone.step(t0, 0, &caps(ALL), Some(&narrow_gs));
    assert_eq!(drone.advert(narrow_gs).pending_width(), None);
}

#[test]
fn a_ground_without_the_width_does_not_echo() {
    let local = caps(0b0_0111);
    let mut ground = WidthFollower::default();
    let announce = advert(&caps(ALL), "drone").switching_to(40);
    ground.step(Instant::now(), &local, Some(&announce));
    assert_eq!(ground.advert(advert(&local, "gs")).pending_width(), None);
}

#[test]
fn losing_the_peer_returns_both_ends_to_the_baseline() {
    let t0 = Instant::now();
    let local = caps(ALL);
    let mut drone = WidthLeader::new(40);
    let mut ground = WidthFollower::default();
    let gs = advert(&local, "gs");
    drone.step(t0, 0, &local, Some(&gs));
    let announce = drone.advert(advert(&local, "drone"));
    ground.step(t0, &local, Some(&announce));
    ground.sent(t0, 0);
    let echo = ground.advert(gs);
    drone.step(t0, 0, &local, Some(&echo));
    let at = t0 + SWITCH_LEAD;
    assert_eq!(drone.step(at, 500_000, &local, Some(&echo)), Some(40));
    assert_eq!(ground.step(at, &local, Some(&announce)), Some(40));
    assert_eq!(drone.step(at, 0, &local, None), Some(20));
    assert_eq!(ground.step(at, &local, None), Some(20));
}
