use std::cmp::Ordering;
use std::time::Duration;

use super::*;
use crate::fleet::{Directive, GeoPoint};
use crate::separation::{climb_offset_m, SEPARATION_HARD_M};
use crate::setpoint::{SetpointKind, MAX_COMMAND_SPEED_MPS};
use crate::status::{STATUS_ARMED, STATUS_GPS_OK, STATUS_GUIDED};

const HOME: (f64, f64) = (12.9716, 77.5946);
/// Height above home, and the home's above mean sea level.
const ALT: f64 = 30.0;
const HOME_MSL: f64 = 870.0;
const MSL: f64 = HOME_MSL + ALT;

fn cfg(mode: &str) -> SwarmControlConfig {
    SwarmControlConfig {
        enabled: true,
        mode: mode.into(),
        experimental_motion: true,
        ..Default::default()
    }
}

fn controller(mode: &str) -> SwarmController {
    SwarmController::new(&cfg(mode))
}

/// A directive for `slots` toward `goal` (a local offset from `own`).
fn directive(mode: SwarmMode, slots: &[u8], goal: Option<Ned>) -> OrdersInForce {
    let o = GeoOrigin::new(HOME.0, HOME.1, MSL);
    let goal = goal.map(|g| {
        let (lat_deg, lon_deg, alt_msl_m) = o.to_geo(g);
        GeoPoint {
            lat_deg,
            lon_deg,
            alt_msl_m,
        }
    });
    let d = Directive {
        mode,
        formation: FormationName::Line,
        spacing_m: 10.0,
        goal,
        slots: slots.iter().copied().collect(),
    };
    OrdersInForce {
        stopped: false,
        directive: Some((1, d)),
    }
}

/// `peer` as a member on `c`'s own table.
fn on_table_of(c: &SwarmController, mut peer: NeighborFix) -> NeighborFix {
    (peer.behaviour, peer.table_hash) = c.membership();
    peer
}

fn own(slot: u8) -> OwnState {
    OwnState {
        slot,
        lat_deg: HOME.0,
        lon_deg: HOME.1,
        alt_rel_m: ALT,
        alt_msl_m: MSL,
        vn: 0.0,
        ve: 0.0,
        vd: 0.0,
        armed: true,
        airborne: true,
        guided: true,
        brake_mps2: crate::barrier::DEFAULT_BRAKE_MPS2,
        // Fresh by default so every existing case still exercises what it was
        // written for; the staleness cases below set this explicitly.
        fix_age: Some(std::time::Duration::ZERO),
    }
}

/// A flying neighbour at a local NED offset from `own`, heard just now and
/// taking part in no behaviour.
fn fix(slot: u8, offset: Ned) -> NeighborFix {
    let o = GeoOrigin::new(HOME.0, HOME.1, MSL);
    let (lat, lon, alt) = o.to_geo(offset);
    NeighborFix {
        slot,
        lat_deg: lat,
        lon_deg: lon,
        alt_msl_m: alt,
        vn: 0.0,
        ve: 0.0,
        vd: 0.0,
        status: STATUS_ARMED | STATUS_GUIDED | STATUS_GPS_OK,
        sender_order: std::cmp::Ordering::Equal,
        age: Duration::ZERO,
        airborne: true,
        behaviour: SwarmMode::Hold,
        table_hash: 0,
    }
}

fn t0() -> Instant {
    Instant::now()
}

mod hard;
mod orders;
mod suppression;

// ---------------------------------------------------------------- precedence

#[test]
fn precedence_is_the_ladder_for_every_combination_of_active_layers() {
    let t = t0();
    // Layers are switched on cumulatively from the bottom of the ladder up, and
    // each addition must take over from the one below it.
    let far = fix(2, Ned::new(60.0, 0.0, 0.0)); // outside every radius
    let near = fix(3, Ned::new(SEPARATION_HARD_M - 1.0, 0.0, 0.0));

    // hold only
    let mut c = controller("hold");
    assert_eq!(c.tick(&own(1), &[far], t).precedence, ModePrecedence::Hold);

    // flocking beats hold
    let mut c = controller("flocking");
    c.set_orders(directive(
        SwarmMode::Flocking,
        &[1, 2, 3],
        Some(Ned::new(1000.0, 0.0, 0.0)),
    ));
    assert_eq!(
        c.tick(&own(1), &[far], t).precedence,
        ModePrecedence::Flocking
    );

    // formation beats flocking (it is a different commanded mode, higher rung)
    let mut c = controller("formation");
    assert_eq!(
        c.tick(&own(1), &[far], t).precedence,
        ModePrecedence::Formation
    );

    // operator beats formation
    let mut c = controller("formation");
    c.set_operator_directive(
        OperatorDirective::Goto {
            lat_deg: HOME.0 + 0.001,
            lon_deg: HOME.1,
            alt_msl_m: MSL,
        },
        t,
    );
    assert_eq!(
        c.tick(&own(1), &[far], t).precedence,
        ModePrecedence::Operator
    );

    // hard separation beats the operator, which is the whole point of the ladder
    let mut c = controller("formation");
    c.set_operator_directive(
        OperatorDirective::Goto {
            lat_deg: HOME.0 + 0.001,
            lon_deg: HOME.1,
            alt_msl_m: MSL,
        },
        t,
    );
    let out = c.tick(&own(1), &[far, near], t);
    assert_eq!(out.precedence, ModePrecedence::HardSeparation);
    assert!(out.emergency);
}

#[test]
fn hard_separation_outranks_every_mode_including_hold() {
    let t = t0();
    let near = fix(2, Ned::new(2.0, 0.0, 0.0));
    for mode in ["hold", "flocking", "formation"] {
        let mut c = controller(mode);
        let out = c.tick(&own(1), &[near], t);
        assert_eq!(
            out.precedence,
            ModePrecedence::HardSeparation,
            "mode {mode} did not yield to the safety layer"
        );
    }
}

#[test]
fn a_directive_that_leaves_this_slot_out_is_not_flown() {
    let t = t0();
    let mut c = controller("formation");
    c.set_orders(directive(SwarmMode::Formation, &[1, 2, 3], None));
    let peer = fix(2, Ned::new(40.0, 0.0, 0.0));
    let out = c.tick(&own(9), &[peer], t);
    assert_eq!(out.precedence, ModePrecedence::Hold);
    assert_eq!(out.suppressed, Some(Suppression::NothingToDo));
    assert_eq!(
        c.membership(),
        (SwarmMode::Hold, 0),
        "it overrides the configured mode rather than falling back to it"
    );
}

#[test]
fn a_member_without_a_fix_leaves_the_formation_command_unchanged() {
    let t = t0();
    // Close to the goal, so the command stays under the speed ceiling: two
    // commands both clamped to it would compare equal whichever way they point.
    let orders = directive(SwarmMode::Formation, &[1, 2], Some(Ned::new(0.5, 5.8, 0.0)));
    let mut alone = controller("hold");
    alone.set_orders(orders);
    let baseline = alone
        .tick(&own(1), &[], t)
        .setpoint
        .expect("a lone drone still flies its own station");
    let speed = f64::from(baseline.vn).hypot(f64::from(baseline.ve));
    assert_eq!(baseline.kind, SetpointKind::Velocity);
    assert!(
        speed > COMMAND_DEADBAND_MPS && speed < MAX_COMMAND_SPEED_MPS,
        "baseline speed {speed} must be a real, unsaturated command"
    );

    // What a fleet member without a 3-D lock beacons: lat/lon/alt all zero,
    // `gps_ok` clear. (0, 0, 0) is a real geodetic point thousands of kilometres
    // from any site, and averaged into the anchor it would command the whole
    // fleet at full rate toward it.
    let mut zero = on_table_of(&alone, fix(2, Ned::ZERO));
    (zero.lat_deg, zero.lon_deg, zero.alt_msl_m) = (0.0, 0.0, 0.0);
    zero.status = STATUS_ARMED | STATUS_GUIDED;
    let mut with_zero = controller("hold");
    with_zero.set_orders(orders);
    let got = with_zero.tick(&own(1), &[zero], t);
    assert_eq!(got.setpoint, Some(baseline));
    assert_eq!(got.precedence, ModePrecedence::Formation);
}

// --------------------------------------------------------------- operator

#[test]
fn an_operator_directive_expires_and_hands_back_to_the_autonomy_layer() {
    let t = t0();
    let mut c = controller("flocking");
    c.set_orders(directive(
        SwarmMode::Flocking,
        &[1, 2, 3],
        Some(Ned::new(1000.0, 0.0, 0.0)),
    ));
    let far = fix(2, Ned::new(60.0, 0.0, 0.0));
    c.set_operator_directive(OperatorDirective::Hold, t);
    assert_eq!(
        c.tick(&own(1), &[far], t).precedence,
        ModePrecedence::Operator
    );
    assert_eq!(
        c.tick(
            &own(1),
            &[far],
            t + OPERATOR_DIRECTIVE_TTL - Duration::from_millis(1)
        )
        .precedence,
        ModePrecedence::Operator
    );
    assert_eq!(
        c.tick(&own(1), &[far], t + OPERATOR_DIRECTIVE_TTL)
            .precedence,
        ModePrecedence::Flocking,
        "a directive whose issuer went quiet must not outrank autonomy forever"
    );
    // Re-issuing renews it.
    let late = t + OPERATOR_DIRECTIVE_TTL;
    c.set_operator_directive(OperatorDirective::Hold, late);
    assert_eq!(
        c.tick(&own(1), &[far], late).precedence,
        ModePrecedence::Operator
    );
    c.clear_operator_directive();
    assert_eq!(
        c.tick(&own(1), &[far], late).precedence,
        ModePrecedence::Flocking
    );
}

#[test]
fn an_operator_goto_commands_toward_the_point_and_saturates() {
    let t = t0();
    let mut c = controller("hold");
    // 1000 m north.
    let (lat, lon, alt) = GeoOrigin::new(HOME.0, HOME.1, MSL).to_geo(Ned::new(1000.0, 0.0, 0.0));
    c.set_operator_directive(
        OperatorDirective::Goto {
            lat_deg: lat,
            lon_deg: lon,
            alt_msl_m: alt,
        },
        t,
    );
    let out = c.tick(&own(1), &[fix(2, Ned::new(0.0, 300.0, 0.0))], t);
    let s = out.setpoint.expect("commanded");
    assert!(s.vn > 0.0 && s.ve.abs() < 1e-3, "{s:?}");
    let speed = (s.vn as f64).hypot(s.ve as f64);
    assert!(
        (speed - MAX_COMMAND_SPEED_MPS).abs() < 1e-3,
        "must saturate, got {speed}"
    );
    assert_eq!(out.precedence, ModePrecedence::Operator);
}

#[test]
fn an_operator_hold_commands_a_stop() {
    let t = t0();
    let mut c = controller("flocking");
    c.set_orders(directive(
        SwarmMode::Flocking,
        &[1, 2],
        Some(Ned::new(5000.0, 0.0, 0.0)),
    ));
    c.set_operator_directive(OperatorDirective::Hold, t);
    let out = c.tick(&own(1), &[fix(2, Ned::new(60.0, 0.0, 0.0))], t);
    let s = out.setpoint.expect("a hold is still a command");
    assert!(
        (s.vn as f64).hypot(s.ve as f64) < 1e-6,
        "a hold must cancel the flocking pull, not blend with it: {s:?}"
    );
    assert_eq!(out.precedence, ModePrecedence::Operator);
}

// ----------------------------------------------------------------- config

#[test]
fn config_drives_the_mode_the_formation_and_the_spacing() {
    let mut c = SwarmController::new(&SwarmControlConfig {
        default_formation: "wedge".into(),
        default_spacing: 20,
        ..cfg("formation")
    });
    assert_eq!(c.mode(), SwarmMode::Formation);
    let peers: Vec<NeighborFix> = (2..=4u8)
        .map(|slot| NeighborFix {
            behaviour: SwarmMode::Formation,
            ..fix(slot, Ned::new(0.0, 30.0 * f64::from(slot), 0.0))
        })
        .collect();
    c.tick(&own(1), &peers, t0());
    assert_eq!(c.formation().name, "wedge");
    assert_eq!(c.formation().offsets.len(), 4);
    let apex = c.formation().station(1).expect("slot 1");
    let wing = c.formation().station(2).expect("slot 2");
    assert!(wing.n < apex.n, "the apex leads: {apex:?} vs {wing:?}");
    // Assert the SPACING, not a station coordinate: the table is translated so
    // its centroid is the origin, so no single offset equals the spacing.
    let stations: Vec<Ned> = (1..=4u8)
        .map(|s| c.formation().station(s).expect("registered"))
        .collect();
    let min = crate::separation::min_pairwise_distance(&stations).expect("four stations");
    assert!(min >= 20.0 * 0.999, "spacing honoured, got {min}");
    assert!(min < 20.0 * 1.5, "and not inflated, got {min}");
}

#[test]
fn reapplying_config_never_disarms_a_live_hard_override() {
    let t = t0();
    let mut c = controller("hold");
    c.tick(&own(1), &[fix(2, Ned::new(1.0, 0.0, 0.0))], t);
    let latch = c.hard_latch().expect("engaged");
    c.apply_config(&cfg("flocking"));
    assert_eq!(
        c.hard_latch(),
        Some(latch),
        "a config reload must not release the safety layer"
    );
    assert_eq!(c.mode(), SwarmMode::Flocking);
}

#[test]
fn a_directive_builds_the_table_from_its_own_slots_whoever_is_heard() {
    let t = t0();
    let mut c = controller("hold");
    c.set_orders(directive(SwarmMode::Formation, &[1, 2, 3, 4, 5], None));
    c.tick(&own(1), &[fix(2, Ned::new(0.0, 40.0, 0.0))], t);
    assert_eq!(
        c.formation().offsets.keys().copied().collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5]
    );
}

// --------------------------------------------------------------- counters

#[test]
fn counters_separate_emissions_from_suppressions_and_engagements() {
    let t = t0();
    let mut c = controller("hold");
    assert_eq!(c.counters(), SwarmControlCounters::default());
    // One suppression (nothing to do).
    c.tick(&own(1), &[fix(2, Ned::new(200.0, 0.0, 0.0))], t);
    assert_eq!(c.counters().ticks_suppressed, 1);
    assert_eq!(c.counters().setpoints_emitted, 0);
    // One engagement plus one emission.
    c.tick(
        &own(1),
        &[fix(2, Ned::new(1.0, 0.0, 0.0))],
        t + CONTROL_PERIOD,
    );
    assert_eq!(c.counters().hard_engagements, 1);
    assert_eq!(c.counters().setpoints_emitted, 1);
    // Still engaged on the next tick: no second engagement counted.
    c.tick(
        &own(1),
        &[fix(2, Ned::new(1.0, 0.0, 0.0))],
        t + CONTROL_PERIOD * 2,
    );
    assert_eq!(c.counters().hard_engagements, 1);
    assert_eq!(c.counters().setpoints_emitted, 2);
}

// ------------------------------------------------------------------ frame

#[test]
fn a_neighbour_with_a_broken_fix_is_dropped_not_flown_into() {
    let t = t0();
    let mut c = controller("hold");
    let mut bad = fix(2, Ned::new(2.0, 0.0, 0.0));
    bad.lat_deg = f64::NAN;
    // The broken fix would be a 2 m breach if it were believed.
    let out = c.tick(&own(1), &[bad], t);
    assert_eq!(out.precedence, ModePrecedence::Hold);
    assert!(!out.emergency, "a NaN fix must not raise a phantom alarm");
    assert_eq!(
        out.suppressed,
        Some(Suppression::NothingToDo),
        "the fix is discarded, leaving an empty table on a fresh clock"
    );
}

#[test]
fn every_emitted_setpoint_is_valid_and_in_the_relative_altitude_frame() {
    let t = t0();
    for mode in ["hold", "flocking", "formation"] {
        let mut c = controller(mode);
        let goal = Some(Ned::new(2000.0, 2000.0, -10.0));
        c.set_orders(match mode {
            "flocking" => directive(SwarmMode::Flocking, &[1, 2, 3], goal),
            "formation" => directive(SwarmMode::Formation, &[1, 2, 3], goal),
            _ => OrdersInForce::default(),
        });
        for k in 0..40u32 {
            let out = c.tick(
                &own(1),
                &[
                    fix(2, Ned::new(5.0, 3.0, 0.0)),
                    fix(3, Ned::new(-12.0, 20.0, -4.0)),
                ],
                t + CONTROL_PERIOD * k,
            );
            if let Some(s) = out.setpoint {
                assert!(s.is_valid(), "mode {mode} tick {k}: {s:?}");
                assert_eq!(s.coordinate_frame(), 6);
                let speed =
                    ((s.vn as f64).powi(2) + (s.ve as f64).powi(2) + (s.vd as f64).powi(2)).sqrt();
                assert!(
                    speed <= MAX_COMMAND_SPEED_MPS + 1e-6,
                    "mode {mode} tick {k} speed {speed}"
                );
            }
        }
    }
}
