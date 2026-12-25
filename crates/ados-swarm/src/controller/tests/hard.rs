//! The hard-separation override.

use super::*;

#[test]
fn the_hard_override_climbs_and_keeps_only_the_repulsive_push() {
    let t = t0();
    let mut c = controller("formation");
    // Neighbour north-east and close: the formation layer's horizontal plan is
    // discarded, but the safety layer's own push away from that neighbour is not.
    let out = c.tick(&own(1), &[fix(2, Ned::new(1.0, 1.0, 0.0))], t);
    let s = out.setpoint.expect("engaged");
    assert_eq!(s.kind, SetpointKind::Velocity);
    assert!(
        s.vn < 0.0 && s.ve < 0.0,
        "pushed away from the offender: {s:?}"
    );
    let horizontal = (s.vn as f64).hypot(s.ve as f64);
    // Bounded by the repulsive law itself, not by a behaviour layer: at 1.41 m the
    // default `1.5 * (1/d - 1/8)` is under 0.9 m/s.
    assert!(
        horizontal < 1.0,
        "this is the safety push, not a manoeuvre: {horizontal}"
    );
    assert!(
        s.vd < 0.0,
        "down-positive, so a climb is negative: {}",
        s.vd
    );
    assert_eq!(out.precedence, ModePrecedence::HardSeparation);
    assert!(out.emergency);

    // A drone with no close neighbour at all cannot be in the override, so the
    // pure-vertical case is reached only through the pin path with the offender
    // already outside the repulsive radius.
    let mut c = controller("hold");
    let out = c.tick(&own(1), &[fix(2, Ned::new(200.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none());
}

#[test]
fn the_climb_target_is_latched_and_ordered_by_slot() {
    let t = t0();
    // Every one of these is below the offender's slot 9, so all of them climb, by
    // an amount that grows with the gap.
    for slot in [1u8, 2, 7, 8] {
        let mut c = controller("hold");
        c.tick(&own(slot), &[fix(9, Ned::new(1.0, 0.0, 0.0))], t);
        let (offender, target) = c.hard_latch().expect("engaged");
        assert_eq!(offender, 9);
        assert!(
            (target - (ALT + climb_offset_m(slot, 9, Ordering::Equal))).abs() < 1e-6,
            "slot {slot} target {target}"
        );
        // The target does NOT walk upward as the vehicle climbs toward it.
        let mut climbing = own(slot);
        climbing.alt_rel_m = ALT + 0.2;
        c.tick(
            &climbing,
            &[fix(9, Ned::new(1.0, 0.0, 0.0))],
            t + CONTROL_PERIOD,
        );
        assert_eq!(c.hard_latch().map(|l| l.1), Some(target), "target drifted");
    }

    // The HIGHER slot holds its altitude rather than climbing, which is what
    // makes the climber's target stationary.
    let mut c = controller("hold");
    c.tick(&own(9), &[fix(1, Ned::new(1.0, 0.0, 0.0))], t);
    let (offender, target) = c.hard_latch().expect("engaged");
    assert_eq!(offender, 1);
    assert!(
        (target - ALT).abs() < 1e-9,
        "the higher slot holds: {target}"
    );

    // Ordered by slot, so two converging drones always deconflict the same way
    // with no negotiation.
    assert!(climb_offset_m(1, 9, Ordering::Equal) > climb_offset_m(2, 9, Ordering::Equal));
    assert_eq!(climb_offset_m(9, 1, Ordering::Equal), 0.0);
}

/// Two drones misprovisioned into one slot, level and converging. Each engages
/// the override against the other; the bus sender id decides which climbs, and
/// exactly one does.
#[test]
fn a_same_slot_pair_engages_with_exactly_one_climber() {
    let t = t0();
    let target_for = |order: Ordering| {
        let mut c = controller("hold");
        let mut peer = fix(5, Ned::new(1.0, 0.0, 0.0));
        peer.sender_order = order;
        c.tick(&own(5), &[peer], t);
        c.hard_latch().expect("engaged").1
    };
    // A's id sorts below B's: A sees Less, B sees Greater.
    let a = target_for(Ordering::Less);
    let b = target_for(Ordering::Greater);
    assert!(a > ALT + 0.1, "the lower id climbs: {a}");
    assert!((b - ALT).abs() < 1e-9, "the higher id holds: {b}");
}

#[test]
fn the_hard_override_dwells_before_releasing() {
    let t = t0();
    let mut c = controller("hold");
    let close = fix(2, Ned::new(2.0, 0.0, 0.0));
    let clear = fix(2, Ned::new(60.0, 0.0, 0.0));
    assert_eq!(
        c.tick(&own(1), &[close], t).precedence,
        ModePrecedence::HardSeparation
    );
    // The geometry clears immediately, but the override holds for the dwell so it
    // cannot chatter at the loop rate.
    let out = c.tick(&own(1), &[clear], t + CONTROL_PERIOD);
    assert_eq!(out.precedence, ModePrecedence::HardSeparation, "chattered");
    assert!(c.hard_latch().is_some());
    let out = c.tick(&own(1), &[clear], t + HARD_DWELL);
    assert_ne!(out.precedence, ModePrecedence::HardSeparation);
    assert!(c.hard_latch().is_none());
    assert!(!out.emergency);
}

#[test]
fn a_trim_does_not_escalate_but_a_pin_does() {
    let t = t0();
    let goto_north = OperatorDirective::Goto {
        lat_deg: HOME.0 + 0.01,
        lon_deg: HOME.1,
        alt_msl_m: MSL,
    };

    // Standing still 6 m short of a neighbour, commanded straight at it. The
    // barrier trims the ceiling down to what 2 m of margin afford - ordinary
    // traffic, and escalating here would freeze every drone in a dense lattice.
    let mut c = controller("hold");
    c.set_operator_directive(goto_north, t);
    let out = c.tick(&own(1), &[fix(2, Ned::new(6.0, 0.0, 0.0))], t);
    assert_eq!(out.precedence, ModePrecedence::Operator, "{out:?}");
    assert!(c.hard_latch().is_none(), "a trim is not an emergency");
    let s = out.setpoint.expect("still commanded, just slower");
    assert!(
        s.vn > 0.0 && (s.vn as f64) < MAX_COMMAND_SPEED_MPS,
        "trimmed, not zeroed: {s:?}"
    );

    // Closer in and already closing at the speed ceiling: the braking
    // distance has eaten the whole margin, so there is no horizontal solution
    // left. That is the deadlock the deterministic vertical rule exists for, and
    // it engages while the vehicle is still outside the 4 m floor.
    let mut c = controller("hold");
    c.set_operator_directive(goto_north, t);
    let mut fast = own(1);
    fast.vn = MAX_COMMAND_SPEED_MPS;
    let out = c.tick(&fast, &[fix(2, Ned::new(5.3, 0.0, 0.0))], t);
    assert_eq!(
        out.precedence,
        ModePrecedence::HardSeparation,
        "pinned before the floor: {out:?}"
    );
    assert_eq!(c.hard_latch().map(|l| l.0), Some(2));
    let s = out.setpoint.expect("engaged");
    // The operator's northward plan is gone; only the repulsive push
    // southward and the climb remain.
    assert!(s.vn < 0.0 && (s.vn as f64) > -0.5, "{s:?}");
    assert_eq!(s.ve, 0.0);
    assert!(s.vd < 0.0);
}
