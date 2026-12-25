//! The ticks that emit nothing, and why.

use super::*;

#[test]
fn an_empty_neighbour_table_for_the_stale_window_emits_no_setpoint() {
    let t = t0();
    let mut c = controller("flocking");
    c.set_orders(directive(
        SwarmMode::Flocking,
        &[1, 2, 3],
        Some(Ned::new(1000.0, 0.0, 0.0)),
    ));

    // Fresh: with a neighbour, it flies.
    let out = c.tick(&own(1), &[fix(2, Ned::new(20.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_some());
    assert_eq!(out.precedence, ModePrecedence::Flocking);

    // Just inside the window with an empty table: still flying on the last fix.
    let out = c.tick(
        &own(1),
        &[],
        t + crate::NEIGHBOR_STALE - Duration::from_millis(1),
    );
    assert!(out.setpoint.is_some(), "must not give up early");

    // At the window: nothing at all.
    let out = c.tick(&own(1), &[], t + crate::NEIGHBOR_STALE);
    assert!(out.setpoint.is_none(), "flew on stale data: {out:?}");
    assert_eq!(out.suppressed, Some(Suppression::NeighborsStale));
    assert_eq!(out.precedence, ModePrecedence::Hold);
    assert!(!out.emergency);

    // And it stays silent while the table stays empty.
    for k in 1..20 {
        let out = c.tick(&own(1), &[], t + crate::NEIGHBOR_STALE + CONTROL_PERIOD * k);
        assert!(out.setpoint.is_none());
    }
    // A fresh beacon revives it immediately.
    let late = t + crate::NEIGHBOR_STALE + Duration::from_secs(5);
    let out = c.tick(&own(1), &[fix(2, Ned::new(20.0, 0.0, 0.0))], late);
    assert!(out.setpoint.is_some(), "a fresh fix must revive the layer");
}

#[test]
fn a_stale_table_releases_the_hard_latch_rather_than_holding_a_climb() {
    let t = t0();
    let mut c = controller("hold");
    assert_eq!(
        c.tick(&own(1), &[fix(2, Ned::new(2.0, 0.0, 0.0))], t)
            .precedence,
        ModePrecedence::HardSeparation
    );
    assert!(c.hard_latch().is_some());
    let out = c.tick(&own(1), &[], t + crate::NEIGHBOR_STALE);
    assert!(
        c.hard_latch().is_none(),
        "a latch on vanished data is stale data"
    );
    assert!(out.setpoint.is_none());
    assert!(!out.emergency);
}

#[test]
fn a_disarmed_vehicle_gets_nothing() {
    let t = t0();
    let mut c = controller("flocking");
    let mut o = own(1);
    o.armed = false;
    let out = c.tick(&o, &[fix(2, Ned::new(2.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none());
    assert_eq!(out.suppressed, Some(Suppression::NotArmed));
    // The separation layer is documented as running "whenever armed", so a
    // disarmed drone must not even flag an emergency at 2 m - it is sitting on
    // the ground next to another drone.
    assert!(!out.emergency);
    assert!(c.hard_latch().is_none());
}

#[test]
fn a_vehicle_on_the_ground_is_never_commanded() {
    let t = t0();
    let mut c = controller("hold");
    c.set_orders(directive(
        SwarmMode::Formation,
        &[1, 2],
        Some(Ned::new(100.0, 0.0, -20.0)),
    ));
    let mut o = own(1);
    o.airborne = false;
    let out = c.tick(&o, &[fix(2, Ned::new(5.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none());
    assert_eq!(out.suppressed, Some(Suppression::Landed));
    assert_eq!(c.membership(), (SwarmMode::Hold, 0));
}

/// A vehicle whose receiver died still holds everybody it last heard, as
/// ghosts. They keep it clear of them; they are not company.
#[test]
fn a_table_of_ghosts_alone_is_nobody_heard() {
    let t = t0();
    let mut c = controller("flocking");
    c.tick(&own(1), &[fix(2, Ned::new(20.0, 0.0, 0.0))], t);
    let mut ghost = fix(2, Ned::new(20.0, 0.0, 0.0));
    ghost.age = crate::NEIGHBOR_STALE;
    let out = c.tick(&own(1), &[ghost], t + crate::NEIGHBOR_STALE);
    assert_eq!(out.suppressed, Some(Suppression::NeighborsStale));
}

#[test]
fn a_vehicle_out_of_guided_gets_nothing_but_still_raises_the_alarm() {
    let t = t0();
    let mut c = controller("flocking");
    let mut o = own(1);
    o.guided = false;
    let out = c.tick(&o, &[fix(2, Ned::new(2.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none(), "setpoints need GUIDED");
    assert_eq!(out.suppressed, Some(Suppression::NotGuided));
    assert!(
        out.emergency,
        "a near miss is a near miss whatever mode the FC is in"
    );
    assert_eq!(out.precedence, ModePrecedence::Hold, "nothing is driving");
}

#[test]
fn a_frozen_own_position_stops_the_controller_commanding() {
    // The partial-stall case, and the one that failed open. Position updates
    // stop while heartbeats continue, so armed and guided stay true and the
    // fix simply freezes. Every neighbour is measured in a frame anchored on
    // that fix, so the controller would keep commanding confidently against
    // where the aircraft used to be.
    let t = t0();
    let mut c = controller("flocking");
    let mut o = own(1);
    o.fix_age = Some(crate::OWN_STATE_STALE);
    let out = c.tick(&o, &[fix(2, Ned::new(2.0, 0.0, 0.0))], t);
    assert!(
        out.setpoint.is_none(),
        "a stale own fix must not command anything"
    );
    assert_eq!(out.suppressed, Some(Suppression::OwnStateStale));
    assert_eq!(out.precedence, ModePrecedence::Hold);
}

#[test]
fn a_position_never_seen_is_treated_as_infinitely_stale() {
    // Absent is not fresh. A controller that has never had a fix has no frame
    // to measure anyone in.
    let t = t0();
    let mut c = controller("flocking");
    let mut o = own(1);
    o.fix_age = None;
    let out = c.tick(&o, &[fix(2, Ned::new(2.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none());
    assert_eq!(out.suppressed, Some(Suppression::OwnStateStale));
}

#[test]
fn own_state_freshness_is_checked_before_the_neighbour_table() {
    // Ordering matters for the diagnosis, not just the outcome. With BOTH the
    // own fix stale and the neighbours stale, the reported reason must be the
    // own fix: it is the one that makes every other reading untrustworthy, and
    // an operator told "neighbours stale" would go looking at the radio.
    let t = t0();
    let mut c = controller("flocking");
    let mut o = own(1);
    o.fix_age = None;
    let out = c.tick(&o, &[], t);
    assert_eq!(out.suppressed, Some(Suppression::OwnStateStale));
}

#[test]
fn a_fresh_fix_just_inside_the_window_still_flies() {
    // The gate must not have become a ban: a fix refreshed inside the window is
    // exactly the normal case at any real telemetry rate.
    let t = t0();
    let mut c = controller("flocking");
    let mut o = own(1);
    o.fix_age = Some(crate::OWN_STATE_STALE - std::time::Duration::from_millis(1));
    let out = c.tick(&o, &[fix(2, Ned::new(2.0, 0.0, 0.0))], t);
    assert_ne!(
        out.suppressed,
        Some(Suppression::OwnStateStale),
        "a fix inside the window is fresh"
    );
}

#[test]
fn a_disabled_swarm_never_commands_anything() {
    let t = t0();
    let mut c = SwarmController::new(&SwarmControlConfig::default());
    let out = c.tick(&own(1), &[fix(2, Ned::new(1.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none());
    assert_eq!(out.suppressed, Some(Suppression::Disabled));
    assert!(!out.emergency);
}

#[test]
fn hold_with_nothing_to_say_emits_nothing() {
    let t = t0();
    let mut c = controller("hold");
    // A neighbour far outside every radius: the safety term is silent, so the
    // layer must be too rather than dribbling zero setpoints at 10 Hz.
    let out = c.tick(&own(1), &[fix(2, Ned::new(200.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none());
    assert_eq!(out.suppressed, Some(Suppression::NothingToDo));
}

#[test]
fn hold_still_applies_the_safety_term_when_a_neighbour_is_close() {
    let t = t0();
    let mut c = controller("hold");
    // Inside the soft radius but outside the hard one: a real repulsive nudge.
    let out = c.tick(&own(1), &[fix(2, Ned::new(4.5, 0.0, 0.0))], t);
    let s = out.setpoint.expect("the safety layer runs whenever armed");
    assert!(s.vn < 0.0, "pushed away from the neighbour: {s:?}");
    assert_eq!(
        out.precedence,
        ModePrecedence::Hold,
        "nothing is OVERRIDING"
    );
}
