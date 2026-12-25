//! The FC stops reporting its position during a lift-off.

use super::*;

fn blind(now_ms: u64) -> Inputs {
    Inputs {
        local: None,
        ..tick(now_ms, LocalPos::default(), 0.7)
    }
}

#[test]
fn off_the_ground_the_fc_lands_after_half_a_second_without_a_position() {
    let mut lo = climbing(1000);
    let up = LocalPos {
        d: -0.1,
        vd: -0.2,
        ..Default::default()
    };
    lo.step(&tick(1020, up, 0.7));
    let mut now = 1020;
    // Until then the climb carries the weight, no more.
    while now < 1500 {
        now += 20;
        match lo.step(&blind(now)) {
            Some(Cmd::Attitude { thrust, .. }) => {
                assert!(thrust <= lo.hover, "climbs blind at {thrust}")
            }
            other => panic!("{now}: {other:?}"),
        }
    }
    now = 1040 + POSITION_LOST_MS;
    assert_eq!(lo.step(&blind(now)), Some(Cmd::Land));
    assert!(lo.lost_position() && lo.stopped().is_none());
    // It stays the FC's: a position that comes back changes nothing.
    assert_eq!(lo.step(&tick(now + 20, up, 0.7)), Some(Cmd::Land));
}

#[test]
fn a_short_gap_lets_the_climb_go_on() {
    let mut lo = climbing(1000);
    lo.step(&tick(1020, LocalPos::default(), 0.7));
    lo.step(&blind(1040));
    lo.step(&blind(1040 + POSITION_LOST_MS - 20));
    let up = LocalPos {
        d: -0.4,
        ..Default::default()
    };
    lo.step(&tick(1040 + POSITION_LOST_MS, up, 0.7));
    assert!(lo.handed_over(), "{:?}", lo.phase);
    assert!(lo.step(&blind(1060 + POSITION_LOST_MS)).is_some());
    assert!(!lo.lost_position());
}

#[test]
fn on_the_ground_the_motors_stop() {
    let mut lo = ramping(1000);
    assert!(lo.step(&blind(1020)).is_some());
    assert!(lo.step(&blind(1020 + POSITION_LOST_MS)).is_none());
    assert_eq!(lo.stopped(), Some(Stop::NoPosition));
}

#[test]
fn a_commit_nobody_can_see_never_cuts_the_thrust() {
    let mut lo = ramping(1000);
    lo.phase = Phase::Commit {
        since: 1000,
        from: 0.5,
        to: 0.65,
    };
    let mut now = 1000;
    let mut landed = false;
    for _ in 0..200 {
        now += 20;
        match lo.step(&blind(now)) {
            Some(Cmd::Land) => {
                landed = true;
                break;
            }
            Some(_) => {}
            None => panic!("thrust cut at {now}: {:?}", lo.stopped()),
        }
    }
    assert!(landed, "the FC never got it: {:?}", lo.phase);
}
