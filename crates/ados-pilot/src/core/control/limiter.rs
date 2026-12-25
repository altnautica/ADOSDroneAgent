//! The one final limiter. Whoever owns motion (the sticks, a hold, a
//! landing, a goto, a skill goal, the swarm) hands it the horizontal
//! velocity they ask; it collects every limit without touching the ask,
//! solves them together ([`solve`]), slews what speeds up or turns, bounds
//! the vertical ([`vertical`]) and is the only place a motion setpoint is
//! built ([`Pilot::send`]).
//!
//! The order of importance: the obstacle brake, the seen space and the speed
//! cap always hold (standing still meets them); then the worst violation of
//! any person's and any other aircraft's distance is least; then the
//! geofence; then the answer is as near the ask as those leave. Every cap
//! plans on one deceleration, the profile's stick braking held to the flight
//! controller's own.

use ados_protocol::pilot::{AvoidMode, AvoidState, Owner};

use super::brake_slew::slew;
use super::subject_guard::{Subject, SUBJECT_SOFT_EXTRA_M};
use super::{brake_limit, progress, stop_cap, Braked, STOPPED_MPS};
use crate::core::{limit, Pilot};
use crate::fc::{MASK_POS_VEL_ACC_YAW, MASK_POS_VEL_YAW, MASK_VELOCITY};
use crate::geo::{self, V2};

mod solve;
#[cfg(test)]
mod tests;
mod vertical;
use solve::{least, solve, worst, Line};
pub(in crate::core) use vertical::VerticalGuard;
pub(super) use vertical::{clamp_d, HOLD_AIRCRAFT_NEAR, HOLD_HEIGHT_UNKNOWN, HOLD_PERSON_NEAR};

/// The velocity last sent counts for this long, ms; older, the FC's own.
const SENT_FRESH_MS: u64 = 100;
/// The slew gives up this much of a back-away, m/s.
const SLEW_TOL_MPS: f32 = 1e-2;
/// A feed-forward past a person's or the fence's cap by less than this is
/// the shaper settling, m/s.
const FF_TOL_MPS: f32 = 1e-3;

/// A horizontal velocity an owner asks.
pub(super) struct NeAsk<'a> {
    pub v: V2,
    /// The speed it may fly at.
    pub v_cap: f32,
    /// The subject a skill's goal names.
    pub subject: Option<&'a Subject>,
    /// How fast the answer may speed up or turn out of an obstacle's brake,
    /// m/s², over the tick of `dt` seconds.
    pub a_up: f32,
    pub dt: f32,
}

/// What the limiter leaves of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Limited {
    pub v: V2,
    /// The terms that acted ([`limit`] bits).
    pub by: u16,
    /// An obstacle, a person or an aircraft changed the ask.
    pub cut: bool,
    /// An obstacle is inside the hard-stop distance.
    pub close: bool,
}

/// Every horizontal limit in force, gathered before any acts.
struct Limits {
    pos: V2,
    vel: V2,
    /// The deceleration every cap plans on, m/s².
    a: f32,
    /// Obstacles are braked for: avoidance is on and its data is fresh.
    brake: bool,
    /// People, the skill's subject and the swarm's aircraft.
    people: Vec<Line>,
    fence: Option<Line>,
}

/// A motion setpoint for the FC.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::core) enum Motion {
    /// A velocity (NED) and a yaw rate.
    Velocity { v: [f32; 3], yaw_rate: f32 },
    /// A position held at a heading, `v` fed forward.
    Hold { p: [f32; 3], v: [f32; 3], yaw: f32 },
    /// The shaped reference: position, velocity, acceleration and heading.
    Track {
        p: [f32; 3],
        v: [f32; 3],
        a: [f32; 3],
        yaw: f32,
    },
}

impl Motion {
    /// No motion, the heading left as it is.
    const STOP: Self = Self::Velocity {
        v: [0.0; 3],
        yaw_rate: 0.0,
    };

    fn is_finite(&self) -> bool {
        let all = |v: &[f32; 3]| v.iter().all(|x| x.is_finite());
        match self {
            Self::Velocity { v, yaw_rate } => all(v) && yaw_rate.is_finite(),
            Self::Hold { p, v, yaw } => all(p) && all(v) && yaw.is_finite(),
            Self::Track { p, v, a, yaw } => all(p) && all(v) && all(a) && yaw.is_finite(),
        }
    }
}

/// `v`, or no motion when it is not a number.
pub(super) fn finite(v: V2) -> V2 {
    if v.iter().all(|x| x.is_finite()) {
        v
    } else {
        [0.0; 2]
    }
}

impl Pilot {
    /// Gather the limits at `now_ms`, every cap planned on `a`, the people
    /// and the swarm's aircraft kept `extra` further off.
    fn limits_at(
        &self,
        subject: Option<&Subject>,
        a: f32,
        extra: f32,
        now_ms: u64,
    ) -> Option<Limits> {
        let l = self.fc.fresh_local(now_ms)?;
        let (pos, vel) = ([l.n, l.e], [l.vn, l.ve]);
        let stale = self.obstacle_data_stale(now_ms);
        let line = |s: &Subject, by: u16| {
            let (u, cap) = self.subject_cap(s, pos, vel, s.keep + extra, a);
            // Unknown obstacles: closing on anyone stops, but nothing is
            // backed blindly into.
            let cap = if stale { cap.max(0.0) } else { cap };
            Line { u, cap, by }
        };
        let people = subject
            .filter(|s| s.armed)
            .map(|s| line(s, limit::SUBJECT))
            .into_iter()
            .chain(self.mover_guards.people().iter().map(|s| {
                // Not armed: the skill's own subject, until its brake is.
                let by = if s.armed {
                    limit::PERSON
                } else {
                    limit::SUBJECT
                };
                line(s, by)
            }))
            .chain(
                self.mover_guards
                    .aircraft()
                    .iter()
                    .map(|s| line(s, limit::AIRCRAFT)),
            )
            .collect();
        let rel = geo::sub(pos, self.fc.home_ne());
        let d = geo::norm(rel);
        let fence = (d > 1e-3).then(|| {
            let u = geo::scale(rel, 1.0 / d);
            let out = geo::dot(vel, u).max(0.0);
            Line {
                u,
                cap: stop_cap(self.settings.pilot.max_dist() - d, out, a, 0.0),
                by: limit::GEOFENCE,
            }
        });
        Some(Limits {
            pos,
            vel,
            a,
            brake: self.settings.pilot.avoid != AvoidMode::Off
                && self.obstacle_data_state(now_ms).is_none(),
            people,
            fence,
        })
    }

    /// What the obstacle brake makes of `v`.
    fn braked(&self, l: &Limits, v: V2, now_ms: u64) -> Braked {
        if !l.brake {
            return Braked {
                v,
                cut: false,
                close: false,
                by: 0,
            };
        }
        let geom = self.brake_geom(self.margin());
        brake_limit(&self.obstacles, l.pos, l.vel, v, l.a, geom, now_ms)
    }

    /// The braking every safety cap plans on, m/s²: what the profile's
    /// sticks brake at, held to the FC's own limit, whatever speed cap is in
    /// force.
    pub(in crate::core) fn brake_mps2(&self) -> f32 {
        self.profile_limits().a_brk
    }

    /// The owner's ask limited, ready to send. With no fresh position
    /// nothing is known: no motion. A back-away the guards ask is held to
    /// the ways a forward camera looked along ([`Pilot::retreat_view`]).
    pub(super) fn limit_ne(&mut self, ask: &NeAsk, now_ms: u64) -> Limited {
        let Some(l) = self.limits_at(ask.subject, self.brake_mps2(), 0.0, now_ms) else {
            return Limited {
                v: [0.0; 2],
                by: 0,
                cut: true,
                close: false,
            };
        };
        let mut out = self.solved(&l, ask, now_ms);
        if let Some((v, by)) = self.held_to_view(&l, out.v, ask, out.by, now_ms) {
            // The operator may back away faster than that by hand.
            let by_hand = self.owner() == Owner::Pilot && self.sessions.owner.is_some();
            let own = by_hand.then(|| self.braked(&l, finite(ask.v), now_ms));
            let clearer = |o: &Braked| worst(&l.people, o.v) < worst(&l.people, v);
            (out.v, out.by) = match own.filter(clearer) {
                Some(o) => (geo::clamp_len(o.v, ask.v_cap), out.by | o.by),
                None => (v, out.by | by),
            };
        }
        if out.by & BRAKED != 0 {
            out.v = self.slewed(&l, out.v, ask, now_ms);
        }
        out
    }

    /// A back-away `v` the guards set (`by`), held to the ways a forward
    /// camera looked along and braked again, with the terms that acted;
    /// `None` where it flies as it is.
    fn held_to_view(
        &mut self,
        l: &Limits,
        v: V2,
        ask: &NeAsk,
        by: u16,
        now_ms: u64,
    ) -> Option<(V2, u16)> {
        let seen = self.retreat_view(v, ask.subject, by, ask.v_cap, now_ms)?;
        let b = self.braked(l, seen, now_ms);
        Some((geo::clamp_len(b.v, ask.v_cap), b.by | limit::SENSING))
    }

    fn solved(&self, l: &Limits, ask: &NeAsk, now_ms: u64) -> Limited {
        let v = finite(ask.v);
        let s = solve(v, &l.people, l.fence, ask.v_cap, |x| {
            self.braked(l, x, now_ms)
        });
        Limited {
            v: s.v,
            by: s.by,
            cut: s.asked.cut || s.by & (limit::SUBJECT | limit::PERSON | limit::AIRCRAFT) != 0,
            close: s.asked.close,
        }
    }

    /// `v` reached from the velocity last sent: speeding up and turning at
    /// no more than the ask's acceleration. A cut holds at once, and so does
    /// as much of a back-away as keeps the people as clear as `v` does.
    fn slewed(&self, l: &Limits, v: V2, ask: &NeAsk, now_ms: u64) -> V2 {
        let from = self
            .sent_ne
            .filter(|(_, at)| now_ms.saturating_sub(*at) <= SENT_FRESH_MS)
            .map_or(l.vel, |(v, _)| v);
        let s = slew(from, v, ask.a_up, ask.dt);
        let most = worst(&l.people, v) + SLEW_TOL_MPS;
        let step = geo::sub(v, s);
        let on = |k: f32| geo::add(s, geo::scale(step, k));
        on(least(1.0, |k| worst(&l.people, on(k)) <= most))
    }

    /// A goal's soft limits, before its velocity is shaped: the same limits
    /// planned on the goal's own acceleration `a`, the people a little
    /// further off, so the shaped velocity slows for them well before
    /// [`Pilot::limit_goal`] would have to cut it. The velocity and the
    /// terms that acted.
    pub(super) fn limit_soft(
        &mut self,
        want: V2,
        subject: Option<&Subject>,
        a: f32,
        v_cap: f32,
        now_ms: u64,
    ) -> (V2, u16) {
        let Some(l) = self.limits_at(subject, a, SUBJECT_SOFT_EXTRA_M, now_ms) else {
            return ([0.0; 2], 0);
        };
        let ask = NeAsk {
            v: want,
            v_cap,
            subject,
            a_up: a,
            dt: 0.0,
        };
        let out = self.solved(&l, &ask, now_ms);
        if out.cut {
            self.note_avoid(want, out.v);
        }
        (out.v, out.by)
    }

    /// A goal's velocity limited: `ask` is what the FC would fly (the shaped
    /// velocity `ff` plus its position loop's pull), `want` the way the goal
    /// would fly. Beside every owner's limits, a velocity the vehicle still
    /// flies past the brake counts as cut, a back-away is held to the ways a
    /// forward camera looked along ([`Pilot::retreat_view`]) and the goal to
    /// the space it has seen ([`Pilot::unseen_hold`]). `None` leaves the
    /// setpoint as planned; else the velocity to fly from where the vehicle
    /// is.
    pub(super) fn limit_goal(
        &mut self,
        ask: &NeAsk,
        ff: V2,
        want: V2,
        limits: &mut u16,
        now_ms: u64,
    ) -> Option<V2> {
        let l = self.limits_at(ask.subject, self.brake_mps2(), 0.0, now_ms)?;
        let out = self.solved(&l, ask, now_ms);
        let flying = self.braked(&l, l.vel, now_ms);
        let mut by = out.by | if flying.cut { flying.by } else { 0 };
        // The feed-forward alone is held to the people and the fence too: a
        // pull the other way must not hide it.
        let ff_past = |l: &Line| l.past(ff) > FF_TOL_MPS;
        by |= l
            .people
            .iter()
            .chain(&l.fence)
            .filter(|l| ff_past(l))
            .fold(0, |b, l| b | l.by);
        let mut changed = by != 0;
        let mut v = if changed {
            geo::clamp_len(out.v, ask.v_cap)
        } else {
            ff
        };
        *limits |= by;
        if let Some((seen, seen_by)) = self.held_to_view(&l, v, ask, *limits, now_ms) {
            by |= seen_by;
            *limits |= seen_by;
            v = seen;
            changed = true;
        }
        if out.cut || flying.cut {
            self.note_avoid(ask.v, v);
        }
        if by & BRAKED != 0 {
            v = self.slewed(&l, v, ask, now_ms);
        }
        if let Some(held) = self.unseen_hold(v, want, ask.subject, *limits, now_ms) {
            *limits |= limit::SENSING;
            v = held;
            changed = true;
        }
        if let Some(f) = l.fence.filter(|f| changed && f.past(v) > 0.0) {
            // A way round seen space may lead out of the fence again.
            if worst(&l.people, geo::sub(v, geo::scale(f.u, f.past(v)))) <= worst(&l.people, v) {
                *limits |= limit::GEOFENCE;
                v = geo::sub(v, geo::scale(f.u, f.past(v)));
            }
        }
        changed.then_some(v)
    }

    /// The published avoid state: whether what is left of `ask` still goes
    /// the way it asked.
    pub(super) fn note_avoid(&mut self, ask: V2, v: V2) {
        self.brake_avoid = if progress(ask, v) < STOPPED_MPS {
            AvoidState::Blocked
        } else {
            AvoidState::Detour
        };
    }

    /// Send a motion setpoint. One that is not all numbers is never sent:
    /// the vehicle is stopped instead.
    pub(in crate::core) fn send(&mut self, m: Motion, now_ms: u64) {
        let m = if m.is_finite() {
            m
        } else {
            tracing::error!(target: "ados_pilot", setpoint = ?m, "pilot_setpoint_not_finite");
            Motion::STOP
        };
        let tx = self.tx();
        let (v, frame) = match m {
            Motion::Velocity { v, yaw_rate } => {
                (v, tx.setpoint(MASK_VELOCITY, [0.0; 3], v, 0.0, yaw_rate))
            }
            Motion::Hold { p, v, yaw } => (v, tx.setpoint(MASK_POS_VEL_YAW, p, v, yaw, 0.0)),
            Motion::Track { p, v, a, yaw } => {
                (v, tx.setpoint_acc(MASK_POS_VEL_ACC_YAW, p, v, a, yaw, 0.0))
            }
        };
        self.sent_ne = Some(([v[0], v[1]], now_ms));
        self.mav(frame);
    }

    /// Stop the vehicle: zero velocity, the heading left as it is.
    pub(in crate::core) fn send_stop(&mut self, now_ms: u64) {
        self.send(Motion::STOP, now_ms);
    }
}

/// The terms of the obstacle brake.
const BRAKED: u16 = limit::HARD_STOP
    | limit::OBSTACLE
    | limit::OBSTACLE_CLOSING
    | limit::SEEN_SPACE
    | limit::CLEARANCE
    | limit::PUSH;
