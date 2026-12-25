//! The group in the simulator, with what goes wrong in a real one: an aircraft
//! left on its pad, pads at different heights, a member that missed a change, a
//! member whose radio died, autopilots that brake gently, and orders heard twice
//! or too late.

use std::time::Duration;

use ados_swarm::scenarios::min_separation;
use ados_swarm::separation::SEPARATION_HARD_M;
use ados_swarm::sim::{SimDrone, SimWorld};
use ados_swarm::{
    Directive, FleetOrders, FleetState, Formation, FormationName, GeoOrigin, GeoPoint, Merged,
    ModePrecedence, Ned, SwarmControlConfig, SwarmMode,
};

const SPACING_M: f64 = 10.0;
const TTL: Duration = Duration::from_secs(300);

fn cfg(mode: &str, shape: &str) -> SwarmControlConfig {
    SwarmControlConfig {
        enabled: true,
        mode: mode.into(),
        experimental_motion: true,
        default_formation: shape.into(),
        default_spacing: SPACING_M as i64,
        ..Default::default()
    }
}

fn origin() -> GeoOrigin {
    GeoOrigin::new(12.9716, 77.5946, 870.0)
}

/// `n` drones abreast at `alt_m`, `SPACING_M` apart, slots from 1.
fn abreast(n: u8, alt_m: f64, cfg: &SwarmControlConfig) -> Vec<SimDrone> {
    (1..=n)
        .map(|slot| {
            let east = f64::from(slot - 1) * SPACING_M;
            SimDrone::new(slot, Ned::new(0.0, east, -alt_m), cfg)
        })
        .collect()
}

fn directive(shape: FormationName, slots: &[u8], goal: Option<Ned>) -> Directive {
    Directive {
        mode: SwarmMode::Formation,
        formation: shape,
        spacing_m: SPACING_M,
        goal: goal.map(|g| {
            let (lat_deg, lon_deg, alt_msl_m) = origin().to_geo(g);
            GeoPoint {
                lat_deg,
                lon_deg,
                alt_msl_m,
            }
        }),
        slots: slots.iter().copied().collect(),
    }
}

/// `d` as a ground station issues it, delivered to everybody.
fn send(ground: &mut FleetState, w: &mut SimWorld, d: Directive) -> FleetOrders {
    ground.direct(d, TTL, 0, 0, w.now()).expect("not stopped");
    let orders = ground.orders(w.now());
    w.broadcast(&orders);
    orders
}

fn pos(w: &SimWorld, slot: u8) -> Ned {
    w.drone(slot).expect("slot").pos
}

/// The worst distance of `slots` from their stations in `shape`, measured from
/// the anchor they imply together.
fn station_error(w: &SimWorld, shape: FormationName, slots: &[u8], flying: &[u8]) -> f64 {
    let table = Formation::built_in(shape, slots, SPACING_M);
    let implied: Vec<Ned> = flying
        .iter()
        .map(|s| pos(w, *s) - table.station(*s).expect("station"))
        .collect();
    let mean = implied
        .iter()
        .fold(Ned::ZERO, |a, p| a + *p)
        .scale(1.0 / implied.len() as f64);
    implied
        .iter()
        .map(|p| (*p - mean).norm())
        .fold(0.0, f64::max)
}

#[test]
fn a_drone_left_on_its_pad_does_not_pull_the_group_down() {
    for mode in ["formation", "flocking"] {
        let c = cfg(mode, "line");
        let mut drones = abreast(3, 30.0, &c);
        drones.push(SimDrone::parked(4, Ned::new(6.0, 13.0, 0.0), &c));
        let mut w = SimWorld::new(origin(), drones);
        let report = w.run(600);
        for sample in &report.samples {
            for (slot, p) in &sample.positions[..3] {
                assert!(
                    -p.d > 20.0,
                    "{mode}: slot {slot} down to {:.1} m at {:.1} s",
                    -p.d,
                    sample.t_s
                );
            }
        }
        assert!(report.min_pairwise_m > SEPARATION_HARD_M, "{mode}");
    }
}

/// The same with the parked aircraft named in the directive: its station stays
/// empty and the others keep theirs.
#[test]
fn a_named_member_that_never_took_off_leaves_an_empty_place() {
    let c = cfg("hold", "line");
    let mut drones = abreast(3, 30.0, &c);
    drones.push(SimDrone::parked(4, Ned::new(0.0, 30.0, 0.0), &c));
    let mut w = SimWorld::new(origin(), drones);
    let mut ground = FleetState::default();
    let slots = [1, 2, 3, 4];
    let goal = Ned::new(40.0, 0.0, -35.0);
    send(
        &mut ground,
        &mut w,
        directive(FormationName::Line, &slots, Some(goal)),
    );
    w.run(900);
    assert!(station_error(&w, FormationName::Line, &slots, &[1, 2, 3]) < 0.5);
    let table = Formation::built_in(FormationName::Line, &slots, SPACING_M);
    for slot in 1..=3 {
        let at = goal + table.station(slot).expect("station");
        assert!((pos(&w, slot) - at).norm() < 0.5, "slot {slot}");
    }
    assert_eq!(pos(&w, 4), Ned::new(0.0, 30.0, 0.0));
}

/// Pads 5 m apart in height. The aircraft fly at one true altitude, where their
/// heights above home read 5 m apart: compared that way, the pair below never
/// comes closer than 5 m on paper while it collides.
#[test]
fn homes_at_different_heights_keep_the_floor_and_fly_level() {
    let c = cfg("hold", "line");
    let drones = vec![
        SimDrone::new(1, Ned::new(0.0, 0.0, -30.0), &c),
        SimDrone::new(2, Ned::new(0.0, 40.0, -30.0), &c).with_home_alt(5.0),
    ];
    let mut w = SimWorld::new(origin(), drones);
    let mut ground = FleetState::default();
    // Each one's station is on the far side of the other.
    let mut swapped = directive(
        FormationName::Column,
        &[1, 2],
        Some(Ned::new(0.0, 20.0, -30.0)),
    );
    send(&mut ground, &mut w, swapped);
    let closing = w.run(600);
    assert!(
        closing.min_pairwise_m > SEPARATION_HARD_M,
        "{:.2} m",
        closing.min_pairwise_m
    );
    assert!(
        (pos(&w, 1).d - pos(&w, 2).d).abs() < 0.5,
        "one true altitude: {:?} {:?}",
        pos(&w, 1),
        pos(&w, 2)
    );
    // And straight through each other: the shape turned end for end.
    w.drone_mut(1).expect("slot 1").pos = Ned::new(-20.0, 20.0, -30.0);
    w.drone_mut(2).expect("slot 2").pos = Ned::new(20.0, 20.0, -30.0);
    swapped.spacing_m = 30.0;
    send(&mut ground, &mut w, swapped);
    let crossing = w.run(1200);
    assert!(
        crossing.min_pairwise_m > SEPARATION_HARD_M,
        "{:.2} m",
        crossing.min_pairwise_m
    );
}

/// The shape is written to two of three aircraft. On different tables the group
/// used to fly off at the mean of the offsets in use; now it holds.
#[test]
fn one_stale_table_holds_the_group_until_it_is_brought_up_to_date() {
    let c = cfg("formation", "line");
    let mut w = SimWorld::new(origin(), abreast(3, 30.0, &c));
    w.run(100);
    let before: Vec<Ned> = (1..=3).map(|s| pos(&w, s)).collect();

    let column = cfg("formation", "column");
    for slot in [2, 3] {
        let d = w.drone_mut(slot).expect("slot");
        d.controller.apply_config(&column);
    }
    let split = w.run(600);
    for (slot, was) in (1u8..=3).zip(&before) {
        let moved = (pos(&w, slot) - *was).norm();
        assert!(moved < 1.0, "slot {slot} moved {moved:.2} m");
        assert_eq!(
            split.last().precedence_of(slot),
            Some(ModePrecedence::Hold),
            "slot {slot} says it is holding"
        );
    }

    w.drone_mut(1)
        .expect("slot 1")
        .controller
        .apply_config(&column);
    let joined = w.run(900);
    assert!(station_error(&w, FormationName::Column, &[1, 2, 3], &[1, 2, 3]) < 0.5);
    assert!(joined.min_pairwise_m > SEPARATION_HARD_M);
}

/// One member's radio dies while the group stands in formation. It holds; nobody
/// closes up over the place it holds.
#[test]
fn a_member_gone_silent_keeps_its_place_and_its_keep_out() {
    let c = cfg("formation", "line");
    let mut w = SimWorld::new(origin(), abreast(4, 30.0, &c));
    w.run(100);
    let held = pos(&w, 2);
    w.drone_mut(2).expect("slot 2").bus_alive = false;
    let report = w.run(900);
    assert!(
        report.min_pairwise_m > SPACING_M - 1.0,
        "{:.2} m",
        report.min_pairwise_m
    );
    assert!((pos(&w, 2) - held).norm() < 0.5, "it holds where it was");
    assert_eq!(
        report.last().neighbors_of(1),
        2,
        "it is not heard any more, and still kept clear of"
    );
    assert!(report.last().emitted_by(1) && !report.last().emitted_by(2));
}

/// The silent one is left behind when the group is sent on, and kept clear of.
#[test]
fn the_group_travels_on_without_a_silent_member() {
    let c = cfg("hold", "line");
    let mut w = SimWorld::new(origin(), abreast(4, 30.0, &c));
    let mut ground = FleetState::default();
    let slots = [1, 2, 3, 4];
    let goal = Some(Ned::new(200.0, 15.0, -40.0));
    send(
        &mut ground,
        &mut w,
        directive(FormationName::Line, &slots, goal),
    );
    w.run(200);
    w.drone_mut(2).expect("slot 2").bus_alive = false;
    let report = w.run(1700);
    assert!(report.min_pairwise_m > SEPARATION_HARD_M);
    assert!(station_error(&w, FormationName::Line, &slots, &[1, 3, 4]) < 0.5);
    assert!((pos(&w, 3).n - 200.0).abs() < 1.0);
    assert!(pos(&w, 2).n < 100.0, "it stopped when it heard nobody");
}

/// A line turned into a wedge sends the outer slots through each other's places.
/// The aircraft brake no harder than their autopilots allow.
#[test]
fn crossing_stations_keep_the_floor_with_the_braking_autopilots_allow() {
    for brake in [2.5, 1.5, 1.0] {
        let c = cfg("hold", "line");
        let mut drones = abreast(5, 30.0, &c);
        for d in &mut drones {
            d.max_accel_mps2 = brake;
        }
        let mut w = SimWorld::new(origin(), drones);
        let mut ground = FleetState::default();
        let slots = [1, 2, 3, 4, 5];
        send(
            &mut ground,
            &mut w,
            directive(FormationName::Wedge, &slots, None),
        );
        let report = w.run(1300);
        assert!(
            report.min_pairwise_m > SEPARATION_HARD_M,
            "{:.2} m braking at {brake} m/s²",
            report.min_pairwise_m
        );
        let error = station_error(&w, FormationName::Wedge, &slots, &slots);
        assert!(error < 1.0, "{error:.2} m off braking at {brake} m/s²");
    }
}

#[test]
fn a_replayed_or_expired_directive_moves_nobody() {
    let c = cfg("hold", "line");
    let mut w = SimWorld::new(origin(), abreast(2, 30.0, &c));
    let mut ground = FleetState::default();
    let far = directive(
        FormationName::Line,
        &[1, 2],
        Some(Ned::new(500.0, 5.0, -30.0)),
    );
    let captured = send(&mut ground, &mut w, far);
    w.run(50);
    assert!(pos(&w, 1).n > 2.0, "it flies the first time");

    // Stopped, then released: the captured frame heard again changes nothing.
    ground.stop(0, 0);
    let stop = ground.orders(w.now());
    assert!(w.broadcast(&stop).iter().all(|(_, m)| m.latch));
    w.run(50);
    let refused = |w: &mut SimWorld, orders: &FleetOrders| {
        let taken = w.broadcast(orders);
        assert!(taken.iter().all(|(_, m)| *m == Merged::default()));
        let from = pos(w, 1);
        let run = w.run(100);
        assert!((pos(w, 1) - from).norm() < 0.2, "slot 1 moved");
        assert!(!run.last().emitted_by(1));
    };
    refused(&mut w, &captured);
    ground.release(0, 0);
    w.broadcast(&ground.orders(w.now()));
    refused(&mut w, &captured);
    refused(&mut w, &stop);

    // A short one runs out by itself, and hearing it again does not revive it.
    ground
        .direct(far, Duration::from_secs(5), 0, 0, w.now())
        .expect("released");
    let short = ground.orders(w.now());
    w.broadcast(&short);
    w.run(20);
    let flying = pos(&w, 1).n;
    w.run(100);
    let stopped = pos(&w, 1).n;
    assert!(stopped > flying);
    refused(&mut w, &short);
    assert!((pos(&w, 1).n - stopped).abs() < 0.2);
}

/// One node missed the stop. It learns it from any other that has it, and only
/// a release lets the group move again.
#[test]
fn a_stop_halts_everybody_who_hears_it_and_stays_latched() {
    let c = cfg("formation", "line");
    let mut w = SimWorld::new(origin(), abreast(3, 30.0, &c));
    let mut ground = FleetState::default();
    let go = directive(
        FormationName::Line,
        &[1, 2, 3],
        Some(Ned::new(400.0, 10.0, -30.0)),
    );
    send(&mut ground, &mut w, go);
    w.run(50);
    w.drone_mut(3).expect("slot 3").bus_alive = false;
    ground.stop(0, 0);
    w.broadcast(&ground.orders(w.now()));
    w.drone_mut(3).expect("slot 3").bus_alive = true;
    assert!(!w.drone(3).expect("slot 3").fleet.stopped());
    let relayed = w.drone(1).expect("slot 1").fleet.orders(w.now());
    w.broadcast(&relayed);
    w.run(50);
    let at: Vec<Ned> = (1..=3).map(|s| pos(&w, s)).collect();
    let halted = w.run(300);
    for slot in 1..=3u8 {
        assert!((pos(&w, slot) - at[usize::from(slot) - 1]).norm() < 0.2);
        assert!(!halted.last().emitted_by(slot), "nothing is sent any more");
    }
    assert!(ground.direct(go, TTL, 0, 0, w.now()).is_none());
    assert!(min_separation(&at).expect("three") > SEPARATION_HARD_M);
}
