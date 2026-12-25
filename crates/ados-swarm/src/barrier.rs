//! The separation layer's override half: a braking-aware closing-rate barrier.
//!
//! # Why a barrier and not just a stronger repulsive gain
//!
//! The default repulsive law is at `1.5·(1/d − 1/8)` m/s, which peaks at
//! 0.19 m/s as a neighbour reaches the 4 m floor. Any goal-seeking term - an
//! operator command, a virtual leader, a formation error - is metres per second
//! of intent, so a summed potential field CANNOT hold a 4 m floor: it is
//! outvoted by two orders of magnitude, and the vehicle sails through the floor
//! before the hard override even notices.
//!
//! The separation layer is applied LAST and OVERRIDES flocking and formation.
//! An override is not a summand. This module
//! implements it as a constraint: after every behaviour layer has had its say,
//! the component of the commanded velocity that closes on a neighbour is capped
//! at what the geometry can afford. Everything perpendicular to that neighbour
//! passes through untouched, so the vehicle still manoeuvres - it just cannot
//! manoeuvre INTO anything.
//!
//! # The guarantee, and why braking distance is in it
//!
//! A cap on the COMMANDED rate alone holds the floor only if the plant reaches
//! the commanded velocity at once. A real multirotor lags by a few hundred
//! milliseconds and then slows no faster than its autopilot allows, about
//! 2.5 m/s² in guided flight. So the allowance comes from a MARGIN, the range
//! less everything already spoken for:
//!
//! * the hard floor;
//! * what the pair closes during [`BARRIER_LAG_S`] at its ACTUAL relative speed;
//! * how far the neighbour may have moved unreported since its beacon, or the
//!   keep-out of one gone silent ([`NeighborState::uncertainty_m`]).
//!
//! [`braking_cap`] turns the margin into the speed from which both vehicles of
//! the pair stop inside it, each braking at `brake` over its own half: the
//! stopping-distance speed `sqrt(2·brake·margin/2)`, blended into a proportional
//! approach near the floor, where the square root would ask for more than
//! `brake`. A neighbour that itself comes at the vehicle faster than that
//! share leaves less, down to nothing ([`allowed_closing_rate`]).
//!
//! The cap is reciprocal without any negotiation: both drones in a converging
//! pair see the same range and the same relative velocity, and each limits its
//! own half of the closure.
//!
//! # Trimming is not an emergency
//!
//! [`BarrierOutcome`] separates two things the arbitration must not conflate. A
//! command being TRIMMED is ordinary: it happens constantly in a dense lattice
//! and the behaviour layer stays in charge. A vehicle being PINNED - allowance at
//! zero while it still wants to close - is the deadlock that only the hard
//! override's deterministic vertical rule can break. Escalating on every trim
//! freezes a whole flock; escalating on none of them lets a pair sit nose to nose
//! forever.

use crate::geo::Ned;
use crate::neighbor::{NearestSet, NeighborState, MAX_NEAREST, UNCERTAINTY_MAX_M};
use crate::separation::SeparationTuning;
use crate::setpoint::MAX_COMMAND_SPEED_MPS;

/// Approach gain close to the floor, 1/s: allowed closing rate per metre of
/// margin.
pub const BARRIER_GAIN_HZ: f64 = 1.0;

/// Plant lag budget, seconds: how long a vehicle keeps its present velocity
/// after the command changes. The control period, the companion's own limiter
/// and the autopilot's velocity loop. Deliberately generous: over-estimating the
/// lag costs a little conservatism, under-estimating it costs the floor.
pub const BARRIER_LAG_S: f64 = 0.8;

/// The braking assumed when the autopilot's own limit is not known, m/s²:
/// ArduCopter's guided default.
pub const DEFAULT_BRAKE_MPS2: f64 = 2.5;

/// The range a reported braking limit is held to, m/s². A limit read above the
/// top says nothing about the neighbour's.
pub const BRAKE_RANGE_MPS2: (f64, f64) = (0.5, DEFAULT_BRAKE_MPS2);

/// Allowance at or below which a vehicle counts as PINNED rather than merely
/// trimmed, m/s. Small enough that ordinary lattice traffic never trips it, large
/// enough that a genuine deadlock is recognised before the geometry gets worse.
pub const HARD_PIN_MPS: f64 = 0.25;

/// Projection passes per call.
///
/// One pass per neighbour is not a solution when several bind at once: enforcing
/// the nearest neighbour's cap can reintroduce closure toward another, which is
/// precisely what happens in a packed flock and is measurably what breaches the
/// floor there. Sweeping the constraint set a few times is Gauss-Seidel on the
/// feasible set - it converges quickly for a satisfiable geometry and the loop
/// exits early when a pass changes nothing.
pub const BARRIER_PASSES: usize = 4;

/// How far out the barrier looks, metres: past where the cap of a pair closing
/// head-on at the speed ceiling first binds, with a neighbour as far off its
/// predicted place as [`UNCERTAINTY_MAX_M`]. Looking less far would let such a
/// pair begin braking late.
pub fn scan_radius(t: &SeparationTuning, brake: f64) -> f64 {
    let v = MAX_COMMAND_SPEED_MPS;
    let bind = v * v / brake + linear_margin(brake) / 2.0;
    t.radius_m
        .max(t.hard_m + bind + 2.0 * v * BARRIER_LAG_S + UNCERTAINTY_MAX_M)
}

/// `brake` made usable: inside [`BRAKE_RANGE_MPS2`], the default when it is not
/// a number.
pub fn sanitised_brake(brake: f64) -> f64 {
    if brake.is_finite() {
        brake.clamp(BRAKE_RANGE_MPS2.0, BRAKE_RANGE_MPS2.1)
    } else {
        DEFAULT_BRAKE_MPS2
    }
}

/// The margin up to which the cap is proportional: there each vehicle of a
/// closing pair slows at exactly `brake`.
fn linear_margin(brake: f64) -> f64 {
    brake / (2.0 * BARRIER_GAIN_HZ * BARRIER_GAIN_HZ)
}

/// The closing speed each vehicle of a pair may hold with `margin` metres
/// between them to stop in, both braking at `brake`, m/s.
pub fn braking_cap(margin: f64, brake: f64) -> f64 {
    let linear = linear_margin(brake);
    if margin.is_nan() || margin <= 0.0 {
        0.0
    } else if margin <= linear {
        BARRIER_GAIN_HZ * margin
    } else {
        (brake * (margin - linear / 2.0)).sqrt()
    }
}

/// What the barrier did to a command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarrierOutcome {
    /// The command after the closing components were capped.
    pub command: Ned,
    /// The nearest neighbour whose cap TRIMMED the command. Ordinary; not an
    /// escalation.
    pub blocked_by: Option<u8>,
    /// Range to the trimming neighbour, metres.
    pub blocked_at_m: f64,
    /// The nearest neighbour that left this vehicle with no usable closing
    /// allowance at all while it still wanted to close. This is the deadlock
    /// signal the hard override escalates on.
    pub pinned_by: Option<u8>,
}

/// How a neighbour stands to this vehicle along the line between them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Closure {
    /// Range, metres.
    pub range_m: f64,
    /// The ACTUAL relative closing speed, m/s; negative when opening.
    pub closing_mps: f64,
    /// The neighbour's own speed toward this vehicle, m/s; negative when it
    /// moves away.
    pub approach_mps: f64,
}

/// Maximum closing rate allowed toward a neighbour, m/s, keeping `hard_m` and a
/// further `uncertainty_m` from it.
///
/// Zero once the lag, the uncertainty and the neighbour's own stopping distance
/// have eaten the margin.
///
/// Deliberately never negative. The barrier is a CAP, and keeping it one is what
/// makes its two invariants hold: opening motion and motion perpendicular to a
/// neighbour pass through untouched, and a command is only ever trimmed, never
/// reversed. Pushing a vehicle backwards is the repulsive term's job
/// ([`crate::separation::repulsion`]) - folding it in here would give the same
/// physical effect two owners and two gains.
pub fn allowed_closing_rate(c: Closure, hard_m: f64, uncertainty_m: f64, brake: f64) -> f64 {
    if !c.closing_mps.is_finite() || !c.approach_mps.is_finite() {
        return 0.0;
    }
    let margin = c.range_m - hard_m - uncertainty_m - c.closing_mps.max(0.0) * BARRIER_LAG_S;
    let approach = c.approach_mps.max(0.0);
    let left = 2.0 * brake * margin - approach * approach;
    if !left.is_finite() || left <= 0.0 {
        return 0.0;
    }
    braking_cap(margin, brake).min(left.sqrt())
}

/// Cap the closing component of `command` toward every neighbour the barrier can
/// see.
///
/// Applied to the SUM of every behaviour layer plus the repulsive term, once, as
/// the last step before a setpoint is emitted. Constraints are swept
/// farthest-neighbour first so the tightest lands last, and the whole sweep is
/// repeated up to [`BARRIER_PASSES`] times so a geometry with several binding
/// neighbours ends up satisfying all of them rather than only the last one
/// applied. `brake` is this vehicle's braking limit, m/s²
/// ([`sanitised_brake`]).
pub fn constrain(
    command: Ned,
    own_vel: Ned,
    neighbors: &[NeighborState],
    t: &SeparationTuning,
    brake: f64,
) -> BarrierOutcome {
    let mut out = BarrierOutcome {
        command,
        blocked_by: None,
        blocked_at_m: f64::INFINITY,
        pinned_by: None,
    };
    if !command.is_finite() {
        out.command = Ned::ZERO;
        return out;
    }
    let brake = sanitised_brake(brake);
    let set = NearestSet::build(neighbors, scan_radius(t, brake), MAX_NEAREST);
    // Index, range, allowance, and whether that allowance is gone for good: not
    // merely because the neighbour's place is uncertain between two beacons.
    let mut ordered = [(0usize, 0.0f64, 0.0f64, false); MAX_NEAREST];
    let mut len = 0usize;
    for (i, d) in set.iter() {
        if d <= f64::EPSILON {
            // Coincident: no closing direction is defined. The geometric breach
            // test in the separation layer owns this case.
            continue;
        }
        let n = &neighbors[i];
        let toward = n.pos.scale(1.0 / d);
        let along = |v: Ned| toward.n * v.n + toward.e * v.e + toward.d * v.d;
        let closure = Closure {
            range_m: d,
            closing_mps: along(own_vel - n.vel),
            approach_mps: -along(n.vel),
        };
        let allowed = allowed_closing_rate(closure, t.hard_m, n.uncertainty_m(), brake);
        let pins = allowed_closing_rate(closure, t.hard_m, 0.0, brake) <= HARD_PIN_MPS;
        ordered[len] = (i, d, allowed, pins);
        len += 1;
    }
    let mut pinned_at = f64::INFINITY;
    for _ in 0..BARRIER_PASSES {
        let mut bound_any = false;
        for &(i, d, allowed, pins) in ordered[..len].iter().rev() {
            let toward = neighbors[i].pos.scale(1.0 / d);
            let closing_cmd =
                out.command.n * toward.n + out.command.e * toward.e + out.command.d * toward.d;
            if closing_cmd <= allowed {
                continue;
            }
            bound_any = true;
            out.command = out.command - toward.scale(closing_cmd - allowed);
            if d < out.blocked_at_m {
                out.blocked_by = Some(neighbors[i].slot);
                out.blocked_at_m = d;
            }
            if pins && d < pinned_at {
                out.pinned_by = Some(neighbors[i].slot);
                pinned_at = d;
            }
        }
        if !bound_any {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests;
