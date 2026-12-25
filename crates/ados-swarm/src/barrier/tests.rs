use super::*;
use crate::separation::{SEPARATION_HARD_M, SEPARATION_RADIUS_M};

const BRAKE: f64 = DEFAULT_BRAKE_MPS2;

fn nbr(slot: u8, n: f64, e: f64, d: f64) -> NeighborState {
    NeighborState::new(slot, Ned::new(n, e, d), Ned::ZERO, 0)
}

fn moving(slot: u8, pos: Ned, vel: Ned) -> NeighborState {
    NeighborState::new(slot, pos, vel, 0)
}

fn t() -> SeparationTuning {
    SeparationTuning::default()
}

fn still(command: Ned, ns: &[NeighborState]) -> BarrierOutcome {
    constrain(command, Ned::ZERO, ns, &t(), BRAKE)
}

/// The allowance at `range_m` from a neighbour at rest, closing at `closing_mps`.
fn allowed(range_m: f64, closing_mps: f64) -> f64 {
    let c = Closure {
        range_m,
        closing_mps,
        approach_mps: 0.0,
    };
    allowed_closing_rate(c, SEPARATION_HARD_M, 0.0, BRAKE)
}

#[test]
fn the_allowance_is_a_cap_that_bottoms_out_at_zero() {
    let floor = SEPARATION_HARD_M;
    assert_eq!(allowed(floor, 0.0), 0.0);
    // Inside the floor it clamps at zero rather than commanding a retreat:
    // reversing a command is the repulsive term's job, not the cap's.
    assert_eq!(allowed(1.0, 0.0), 0.0);
    assert_eq!(allowed(0.0, 5.0), 0.0);
    assert!(allowed(SEPARATION_RADIUS_M, 0.0) > 2.0);
    assert_eq!(allowed(f64::NAN, 0.0), 0.0);
    assert_eq!(allowed(8.0, f64::NAN), 0.0);
}

/// Two vehicles that brake at `brake` from the allowed speed stop inside the
/// margin, at every margin.
#[test]
fn a_pair_stops_inside_the_margin_from_the_allowed_speed() {
    for brake in [0.5, 1.0, 1.5, 2.5] {
        let mut last = 0.0;
        for tenths in 1..200 {
            let margin = tenths as f64 / 10.0;
            let v = braking_cap(margin, brake);
            assert!(v > last, "the cap grows with the margin");
            assert!(
                v * v / brake <= margin,
                "{v} m/s each needs {} m of the {margin} m there are at {brake} m/s²",
                v * v / brake
            );
            last = v;
        }
    }
}

#[test]
fn lag_and_uncertainty_come_off_the_margin() {
    let base = allowed(10.0, 0.0);
    assert!(allowed(10.0, 4.0) < base, "what the pair closes meanwhile");
    assert_eq!(allowed(7.0, 4.0), 0.0, "3.2 m of the 3 m are already spent");
    // Opening is never charged a lag distance.
    assert_eq!(allowed(8.0, -10.0), allowed(8.0, 0.0));
    let c = Closure {
        range_m: 10.0,
        closing_mps: 0.0,
        approach_mps: 0.0,
    };
    let vague = allowed_closing_rate(c, SEPARATION_HARD_M, 2.0, BRAKE);
    assert_eq!(vague, allowed(8.0, 0.0), "2 m of doubt is 2 m less range");
}

/// A neighbour coming on faster than its half of the margin affords leaves this
/// vehicle less, down to nothing.
#[test]
fn a_neighbour_that_cannot_stop_in_its_half_takes_from_ours() {
    let with_approach = |approach_mps: f64| {
        let c = Closure {
            range_m: 12.0,
            closing_mps: 0.0,
            approach_mps,
        };
        allowed_closing_rate(c, SEPARATION_HARD_M, 0.0, BRAKE)
    };
    assert_eq!(with_approach(1.0), with_approach(-3.0));
    assert!(with_approach(6.0) < with_approach(1.0));
    assert_eq!(
        with_approach(7.0),
        0.0,
        "it needs 9.8 m to stop, there are 8"
    );
}

#[test]
fn the_barrier_sees_a_neighbour_before_its_cap_can_bind() {
    for brake in [0.5, 2.5] {
        let r = scan_radius(&t(), brake);
        assert!(r > SEPARATION_RADIUS_M, "{r}");
        // At the edge, closing head-on at the ceiling on a neighbour as far off
        // its place as one can be, full speed is still allowed.
        let v = MAX_COMMAND_SPEED_MPS;
        let c = Closure {
            range_m: r,
            closing_mps: 2.0 * v,
            approach_mps: v,
        };
        let at_edge = allowed_closing_rate(c, SEPARATION_HARD_M, UNCERTAINTY_MAX_M, brake);
        assert!(at_edge >= v - 1e-9, "{at_edge} at {brake} m/s²");
    }
    // A hand-widened soft radius still governs when it is the larger.
    let wide = SeparationTuning {
        radius_m: 60.0,
        ..Default::default()
    };
    assert_eq!(scan_radius(&wide, BRAKE), 60.0);
}

#[test]
fn a_reported_braking_limit_is_held_to_the_usable_range() {
    assert_eq!(sanitised_brake(1.5), 1.5);
    assert_eq!(sanitised_brake(0.0), BRAKE_RANGE_MPS2.0);
    assert_eq!(sanitised_brake(-3.0), BRAKE_RANGE_MPS2.0);
    assert_eq!(sanitised_brake(9.0), BRAKE_RANGE_MPS2.1);
    assert_eq!(sanitised_brake(f64::NAN), DEFAULT_BRAKE_MPS2);
}

#[test]
fn a_command_that_closes_too_fast_is_capped_to_the_allowance() {
    // Neighbour 5 m north, both stationary: 1 m of margin allows 1 m/s. A 6 m/s
    // northward command is cut to exactly that.
    let out = still(Ned::new(6.0, 0.0, 0.0), &[nbr(2, 5.0, 0.0, 0.0)]);
    assert!((out.command.n - 1.0).abs() < 1e-12, "{:?}", out.command);
    assert_eq!(out.blocked_by, Some(2));
    assert!((out.blocked_at_m - 5.0).abs() < 1e-12);
    assert_eq!(out.pinned_by, None, "1 m/s of headroom is not a deadlock");
}

#[test]
fn a_command_inside_the_allowance_passes_through_untouched() {
    let cmd = Ned::new(0.5, 0.0, 0.0);
    let out = still(cmd, &[nbr(2, 5.0, 0.0, 0.0)]);
    assert_eq!(out.command, cmd);
    assert_eq!(out.blocked_by, None);
    assert_eq!(out.pinned_by, None);
}

#[test]
fn opening_and_perpendicular_motion_is_never_restricted() {
    let ns = [nbr(2, 4.5, 0.0, 0.0)];
    // Straight away from the neighbour at full speed: untouched.
    let away = still(Ned::new(-10.0, 0.0, 0.0), &ns);
    assert_eq!(away.command, Ned::new(-10.0, 0.0, 0.0));
    assert_eq!(away.blocked_by, None);
    // Sideways at full speed: untouched. The drone must still manoeuvre.
    let across = still(Ned::new(0.0, 10.0, 0.0), &ns);
    assert!((across.command.e - 10.0).abs() < 1e-12);
    assert!(across.command.n.abs() < 1e-12);
    assert_eq!(across.blocked_by, None);
}

#[test]
fn only_the_closing_component_is_removed() {
    // 45 degrees: half the command closes, half is across.
    let out = still(Ned::new(6.0, 6.0, 0.0), &[nbr(2, 5.0, 0.0, 0.0)]);
    assert!(
        (out.command.n - 1.0).abs() < 1e-12,
        "closing capped to 1 m/s"
    );
    assert!((out.command.e - 6.0).abs() < 1e-12, "across untouched");
}

#[test]
fn at_the_floor_the_vehicle_is_pinned_not_merely_trimmed() {
    let out = still(
        Ned::new(9.0, 0.0, 0.0),
        &[nbr(2, SEPARATION_HARD_M - 0.5, 0.0, 0.0)],
    );
    assert!(out.command.n.abs() < 1e-12, "{:?}", out.command);
    assert_eq!(out.blocked_by, Some(2));
    assert_eq!(
        out.pinned_by,
        Some(2),
        "no closing allowance at all is the deadlock the vertical rule breaks"
    );
}

#[test]
fn a_fast_approach_is_trimmed_hard_without_being_called_a_deadlock() {
    // 8 m out, closing at the ceiling: 2 m of the 4 m go in the lag, so the
    // command is cut but the vehicle is plainly not deadlocked.
    let v = MAX_COMMAND_SPEED_MPS;
    let ns = [moving(2, Ned::new(8.0, 0.0, 0.0), Ned::ZERO)];
    let out = constrain(
        Ned::new(v, 0.0, 0.0),
        Ned::new(v, 0.0, 0.0),
        &ns,
        &t(),
        BRAKE,
    );
    assert!(
        out.command.n > 1.0 && out.command.n < v,
        "{:?}",
        out.command
    );
    assert_eq!(out.blocked_by, Some(2));
    assert_eq!(
        out.pinned_by, None,
        "an ordinary trim must not freeze a flock"
    );
}

/// A silent neighbour's keep-out closes the way to it, and never reads as the
/// deadlock the climb exists for.
#[test]
fn a_ghosts_keep_out_blocks_without_pinning() {
    let ghost = nbr(2, 10.0, 0.0, 0.0).with_age(8.0);
    assert!(ghost.is_ghost());
    let out = still(Ned::new(2.0, 1.0, 0.0), &[ghost]);
    assert_eq!(out.command, Ned::new(0.0, 1.0, 0.0));
    assert_eq!(out.blocked_by, Some(2));
    assert_eq!(out.pinned_by, None);
    // Heard again at the same place, the way is open.
    let heard = nbr(2, 10.0, 0.0, 0.0);
    assert_eq!(still(Ned::new(2.0, 1.0, 0.0), &[heard]).blocked_by, None);
}

#[test]
fn a_neighbour_fleeing_ahead_of_us_is_not_a_closure() {
    // 6 m ahead and running away at the same speed: relative closing is zero,
    // so the allowance is the full standing margin and a chase is allowed.
    let ns = [moving(2, Ned::new(6.0, 0.0, 0.0), Ned::new(8.0, 0.0, 0.0))];
    let out = constrain(
        Ned::new(8.0, 0.0, 0.0),
        Ned::new(8.0, 0.0, 0.0),
        &ns,
        &t(),
        BRAKE,
    );
    assert!(
        (out.command.n - braking_cap(2.0, BRAKE)).abs() < 1e-9,
        "{:?}",
        out.command
    );
    assert_eq!(out.pinned_by, None);
}

#[test]
fn the_nearest_neighbour_wins_when_several_bind() {
    let ns = [nbr(2, 7.0, 0.0, 0.0), nbr(9, 4.2, 0.0, 0.0)];
    let out = still(Ned::new(8.0, 0.0, 0.0), &ns);
    assert!(
        (out.command.n - 0.2).abs() < 1e-9,
        "the 4.2 m cap must hold, got {:?}",
        out.command
    );
    assert_eq!(out.blocked_by, Some(9), "reported offender is the nearest");
    assert_eq!(out.pinned_by, Some(9), "0.2 m/s is under the pin threshold");
}

#[test]
fn opposing_neighbours_leave_a_command_that_escapes_both() {
    let ns = [nbr(2, 4.5, 0.0, 0.0), nbr(3, -4.5, 0.0, 0.0)];
    let out = still(Ned::new(5.0, 2.0, 0.0), &ns);
    assert!(
        out.command.n.abs() < 0.51,
        "north closure capped: {:?}",
        out.command
    );
    assert!(
        out.command.n > -0.51,
        "not shoved into the southern neighbour"
    );
    assert!(
        (out.command.e - 2.0).abs() < 1e-12,
        "the escape lane stays open"
    );
}

#[test]
fn neighbours_beyond_the_scan_radius_do_not_constrain() {
    let r = scan_radius(&t(), BRAKE);
    let ns = [nbr(2, r + 0.1, 0.0, 0.0)];
    let out = still(Ned::new(10.0, 0.0, 0.0), &ns);
    assert_eq!(out.command, Ned::new(10.0, 0.0, 0.0));
    assert_eq!(out.blocked_by, None);
}

#[test]
fn a_non_finite_command_is_zeroed_not_radiated() {
    let out = still(Ned::new(f64::NAN, 0.0, 0.0), &[nbr(2, 5.0, 0.0, 0.0)]);
    assert_eq!(out.command, Ned::ZERO);
}

#[test]
fn a_coincident_neighbour_is_skipped_without_poisoning_the_command() {
    let out = still(Ned::new(3.0, 0.0, 0.0), &[nbr(2, 0.0, 0.0, 0.0)]);
    assert!(out.command.is_finite());
    assert_eq!(out.command, Ned::new(3.0, 0.0, 0.0));
}

/// The guarantee, integrated: two drones commanded at each other from 40 m at
/// the speed ceiling, each applying its own half of the barrier at 10 Hz to a
/// neighbour it only hears every `beacon_ticks`, against a plant that lags by
/// `tau` and changes velocity no faster than its autopilot allows.
#[test]
fn the_floor_holds_with_the_braking_an_autopilot_allows_and_old_beacons() {
    const DT: f64 = 0.1;
    let run = |brake: f64, tau: f64, beacon_ticks: usize| {
        // Position and velocity along the line, then the last beacon of each.
        let mut pair = [(0.0f64, 0.0f64), (40.0, 0.0)];
        let mut heard = pair;
        let mut min_gap = f64::INFINITY;
        for tick in 0..1200usize {
            let age = (tick % beacon_ticks) as f64 * DT;
            if tick % beacon_ticks == 0 {
                heard = pair;
            }
            min_gap = min_gap.min(pair[1].0 - pair[0].0);
            let command = |me: usize| {
                let peer = heard[1 - me];
                let at = peer.0 + peer.1 * age - pair[me].0;
                let ns =
                    [moving(2, Ned::new(at, 0.0, 0.0), Ned::new(peer.1, 0.0, 0.0)).with_age(age)];
                let toward = if me == 0 { 1.0 } else { -1.0 };
                constrain(
                    Ned::new(toward * MAX_COMMAND_SPEED_MPS, 0.0, 0.0),
                    Ned::new(pair[me].1, 0.0, 0.0),
                    &ns,
                    &t(),
                    brake,
                )
                .command
                .n
            };
            let commands = [command(0), command(1)];
            for ((p, v), c) in pair.iter_mut().zip(commands) {
                *v += ((c - *v) * (DT / tau)).clamp(-brake * DT, brake * DT);
                *p += *v * DT;
            }
        }
        (min_gap, pair[1].0 - pair[0].0)
    };
    for brake in [1.0, 1.5, 2.5] {
        for tau in [DT, 0.3] {
            // Every tick, the nominal 2 Hz, and with one beacon in two lost.
            for beacon_ticks in [1, 5, 10] {
                let (min, end) = run(brake, tau, beacon_ticks);
                let case = format!("{brake} m/s², tau {tau} s, a beacon per {beacon_ticks} ticks");
                assert!(min > SEPARATION_HARD_M - 0.02, "{case}: {min} m");
                assert!(end < SEPARATION_HARD_M + 1.5, "{case}: stopped {end} m out");
            }
        }
    }
}
