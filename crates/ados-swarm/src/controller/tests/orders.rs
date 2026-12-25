//! Who takes part in a behaviour, on which table, and the fleet stop.

use super::*;

#[test]
fn a_member_on_another_table_holds_the_vehicle_until_both_agree() {
    let t = t0();
    let mut c = controller("hold");
    c.set_orders(directive(
        SwarmMode::Formation,
        &[1, 2],
        Some(Ned::new(300.0, 0.0, 0.0)),
    ));
    let far = fix(2, Ned::new(0.0, 60.0, 0.0));
    c.tick(&own(1), &[far], t);
    let agreed = on_table_of(&c, far);
    let mut stale = agreed;
    stale.table_hash ^= 1;

    let out = c.tick(&own(1), &[stale], t + CONTROL_PERIOD);
    let s = out.setpoint.expect("told to hold still, not left coasting");
    assert_eq!((s.vn, s.ve, s.vd), (0.0, 0.0, 0.0));
    assert_eq!(out.precedence, ModePrecedence::Hold);
    assert_eq!(
        c.membership(),
        (agreed.behaviour, agreed.table_hash),
        "it still reports its own table, or nobody could ever agree with it"
    );

    let out = c.tick(&own(1), &[agreed], t + CONTROL_PERIOD * 2);
    assert_eq!(out.precedence, ModePrecedence::Formation);
    assert!(out.setpoint.expect("flies").vn > 0.0);

    // The same disagreement from a drone on the ground, or one gone silent, is
    // no member's and holds nobody.
    let mut parked = stale;
    parked.airborne = false;
    let mut ghost = stale;
    ghost.age = crate::NEIGHBOR_STALE;
    for other in [parked, ghost] {
        let out = c.tick(&own(1), &[other], t + CONTROL_PERIOD * 3);
        assert_eq!(out.precedence, ModePrecedence::Formation, "{other:?}");
    }
}

#[test]
fn a_silent_member_keeps_its_place_in_the_configured_formation() {
    let t = t0();
    let mut c = controller("formation");
    let mut peers = [
        fix(2, Ned::new(0.0, 10.0, 0.0)),
        fix(3, Ned::new(0.0, 20.0, 0.0)),
    ];
    for p in &mut peers {
        p.behaviour = SwarmMode::Formation;
    }
    c.tick(&own(1), &peers, t);
    let hash = c.membership().1;
    peers[0].age = crate::NEIGHBOR_STALE;
    c.tick(&own(1), &peers, t + CONTROL_PERIOD);
    assert_eq!(c.membership().1, hash, "nobody is sent through its spot");
    assert!(c.formation().station(2).is_some());
    // Heard again on its way home, it is out of the shape.
    peers[0].age = Duration::ZERO;
    peers[0].behaviour = SwarmMode::Hold;
    c.tick(&own(1), &peers, t + CONTROL_PERIOD * 2);
    assert_eq!(c.formation().station(2), None);
}

#[test]
fn a_directive_does_not_move_a_vehicle_whose_motion_is_locked() {
    let t = t0();
    let mut c = SwarmController::new(&SwarmControlConfig {
        experimental_motion: false,
        ..cfg("hold")
    });
    c.set_orders(directive(
        SwarmMode::Flocking,
        &[1, 2],
        Some(Ned::new(300.0, 0.0, 0.0)),
    ));
    let out = c.tick(&own(1), &[fix(2, Ned::new(60.0, 0.0, 0.0))], t);
    assert!(out.setpoint.is_none());
    assert_eq!(c.membership(), (SwarmMode::Hold, 0));
}

/// Pads 5 m apart in height, both aircraft at the same true altitude. Compared
/// by height above home they would read 5 m clear of each other.
#[test]
fn neighbours_are_compared_above_sea_level_not_above_home() {
    let t = t0();
    let mut c = controller("hold");
    let mut me = own(1);
    me.alt_rel_m = ALT - 5.0;
    let out = c.tick(&me, &[fix(2, Ned::new(2.0, 0.0, 0.0))], t);
    assert!(out.emergency, "2 m apart is a breach");
    let below = c.hard_latch().expect("engaged").1;
    assert!(
        below > me.alt_rel_m && below < me.alt_rel_m + 2.0,
        "the climb is still measured from this vehicle's own home: {below}"
    );
}

#[test]
fn a_stop_brakes_the_vehicle_then_leaves_it_alone_until_released() {
    let t = t0();
    let mut c = controller("hold");
    let go = directive(
        SwarmMode::Flocking,
        &[1, 2],
        Some(Ned::new(1000.0, 0.0, 0.0)),
    );
    let far = [fix(2, Ned::new(60.0, 0.0, 0.0))];
    c.set_orders(go);
    assert!(c.tick(&own(1), &far, t).setpoint.expect("flying").vn > 0.0);

    let stopped = OrdersInForce {
        stopped: true,
        directive: None,
    };
    c.set_orders(stopped);
    let mut now = t;
    for _ in 0..10 {
        now += CONTROL_PERIOD;
        let out = c.tick(&own(1), &far, now);
        let s = out.setpoint.expect("told to stop");
        assert_eq!((s.vn, s.ve, s.vd), (0.0, 0.0, 0.0));
        assert_eq!(out.precedence, ModePrecedence::Hold);
        assert_eq!(c.membership(), (SwarmMode::Hold, 0), "nobody follows it");
    }
    now += STOP_BRAKE;
    let out = c.tick(&own(1), &far, now);
    assert_eq!(out.suppressed, Some(Suppression::Stopped));
    // Even with a neighbour inside the hard floor nothing is flown, and the
    // alarm says so.
    let out = c.tick(&own(1), &[fix(2, Ned::new(2.0, 0.0, 0.0))], now);
    assert!(out.setpoint.is_none() && out.emergency);

    c.set_orders(go);
    let out = c.tick(&own(1), &far, now + CONTROL_PERIOD);
    assert_eq!(out.precedence, ModePrecedence::Flocking);
}

#[test]
fn a_layer_that_lets_go_stops_the_vehicle_first() {
    let t = t0();
    let mut c = controller("hold");
    c.set_orders(directive(
        SwarmMode::Flocking,
        &[1, 2],
        Some(Ned::new(1000.0, 0.0, 0.0)),
    ));
    let far = [fix(2, Ned::new(60.0, 0.0, 0.0))];
    c.tick(&own(1), &far, t);
    // The directive ran out.
    c.set_orders(OrdersInForce::default());
    let out = c.tick(&own(1), &far, t + CONTROL_PERIOD);
    assert_eq!(
        out.setpoint.map(|s| (s.vn, s.ve, s.vd)),
        Some((0.0, 0.0, 0.0))
    );
    assert_eq!(out.precedence, ModePrecedence::Hold);
    let out = c.tick(&own(1), &far, t + STOP_BRAKE);
    assert_eq!(out.suppressed, Some(Suppression::NothingToDo));
}

#[test]
fn the_active_level_is_reported_not_the_commanded_one() {
    let t = t0();
    let mut c = controller("formation");
    assert_eq!(c.mode(), SwarmMode::Formation);
    let out = c.tick(&own(1), &[fix(2, Ned::new(1.5, 0.0, 0.0))], t);
    assert_eq!(out.precedence, ModePrecedence::HardSeparation);
    assert_eq!(c.precedence(), ModePrecedence::HardSeparation);
    assert_eq!(
        c.mode(),
        SwarmMode::Formation,
        "the commanded mode is unchanged; only the ACTIVE level differs"
    );
    assert_eq!(c.precedence().as_wire(), "hard-separation");
}
