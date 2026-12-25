//! The separation guard: every person the pilot tracks (and every mover of
//! unknown kind, which may be one, [`crate::obstacles::Movers`]) is kept at
//! least [`PERSON_SEP_M`] off horizontally, its uncertainty and
//! [`GUARD_ROOM_M`] on top, unless the vehicle flies [`OVER_HEAD_M`] over
//! their head. Each is a limit of the final limiter ([`super::limiter`]):
//! the speed toward the person held to what still stops outside the kept
//! distance given their own motion, and backing away inside it. It needs no
//! planner and no scan: whatever the owner asks, tracks that exist are kept
//! clear of. The swarm's other aircraft are kept clear of beside them
//! ([`super::aircraft_guard`]).

use ados_protocol::pilot::{AvoidMode, Owner, SensingTier};

use super::aircraft_guard;
use super::subject_guard::{own_track_keep_m, Subject};
use crate::core::Pilot;
use crate::geo::{self, V2};
use crate::obstacles::{Mover, MoverFlight, OVER_HEAD_M, PERSON_H_M, PERSON_SEP_M};

/// A forward-only sensor turns to a person once they are this near the
/// distance the guard keeps from them, m.
pub const LOOK_ZONE_M: f32 = 2.0;

/// Room kept beyond the separation, m: the tracker's lag and the FC's
/// tracking error.
pub const GUARD_ROOM_M: f32 = 0.3;
/// The kept distance grows by this many of the mover's one-sigma ...
const GUARD_SIGMAS: f32 = 2.0;
/// ... by at most this much, m.
const GUARD_SIGMA_MAX_M: f32 = 1.0;

/// The horizontal distance the guard keeps from `m` at `now_ms`, m.
pub fn guard_keep_m(m: &Mover, now_ms: u64) -> f32 {
    PERSON_SEP_M + GUARD_ROOM_M + (GUARD_SIGMAS * m.sigma_at(now_ms)).min(GUARD_SIGMA_MAX_M)
}

/// Whom the guard keeps clear of this tick ([`Pilot::mover_guards()`]), held
/// in buffers the pilot reuses.
#[derive(Debug, Default)]
pub(crate) struct MoverGuards {
    people: Vec<Subject>,
    aircraft: Vec<Subject>,
}

impl MoverGuards {
    /// The people kept clear of this tick.
    pub(super) fn people(&self) -> &[Subject] {
        &self.people
    }

    /// The swarm's aircraft kept clear of this tick.
    pub(super) fn aircraft(&self) -> &[Subject] {
        &self.aircraft
    }
}

impl Pilot {
    /// Before each grid rebuild: the margin the planners keep and whether
    /// the vehicle flies over a person's head (its height above ground less
    /// a person's [`PERSON_H_M`] at least [`OVER_HEAD_M`]; unknown, it does
    /// not).
    pub(super) fn mover_flight(&mut self, now_ms: u64) {
        let over_head = self
            .agl(now_ms)
            .is_some_and(|a| a - PERSON_H_M >= OVER_HEAD_M);
        // The skill's own subject: its camera track when the goal names it,
        // else where the goal puts it.
        let goal = (self.owner() == Owner::Skill)
            .then(|| self.auth.lease()?.goal.as_ref())
            .flatten();
        let subject = goal.and_then(|g| g.subject_ne);
        let subject_track = goal.and_then(|g| g.subject_ref);
        self.obstacles.movers.flight = MoverFlight {
            margin: self.margin(),
            over_head,
            subject,
            subject_track,
        };
    }

    /// With a forward-only sensing tier (`depth`, `camera`), the bearing to
    /// the nearest person within [`LOOK_ZONE_M`] of the distance the guard
    /// keeps from them: the sensor turns to whoever the guard acts on, so
    /// their track stays measured. `None` otherwise.
    pub(super) fn mover_look(&self, pos: V2, now_ms: u64) -> Option<f32> {
        let tier = self.sensing.map(|s| s.tier)?;
        if !matches!(tier, SensingTier::Depth | SensingTier::Camera) {
            return None;
        }
        self.obstacles
            .movers
            .guarded(now_ms)
            .filter(|m| m.is_person())
            .map(|m| (m.at(now_ms), guard_keep_m(m, now_ms)))
            .map(|(p, keep)| (p, geo::dist(p, pos) - keep))
            .filter(|&(_, d)| d <= LOOK_ZONE_M)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(p, _)| geo::bearing_of(geo::sub(p, pos)))
    }

    /// Before each tick flies: the people and the aircraft the limiter keeps
    /// clear of now, as subjects armed at once (a tracker's person needs no
    /// settling), into [`MoverGuards`]. A skill's own subject is one of the
    /// people until the subject brake is armed, kept the distance that brake
    /// will keep: the hand-over then steps nothing. Whoever owns motion, with
    /// or without a scan; only an operator's sticks with avoidance switched
    /// off fly where they are pointed.
    pub(super) fn mover_guards(&mut self, now_ms: u64) {
        self.mover_flight(now_ms);
        let bare = self.settings.pilot.avoid == AvoidMode::Off
            && self.owner() == Owner::Pilot
            && self.sessions.owner.is_some();
        let armed = self
            .auth
            .lease()
            .is_some_and(|l| self.subject_track.armed(l.id, now_ms));
        let body = self.settings.pilot.body_radius_m();
        let least = self.intent_keep_m();
        let guards = &mut self.mover_guards;
        guards.people.clear();
        guards.aircraft.clear();
        if bare {
            return;
        }
        guards.people.extend(
            self.obstacles
                .movers
                .guarded(now_ms)
                .filter(|m| m.is_person())
                .map(|m| Subject {
                    ne: m.at(now_ms),
                    keep: guard_keep_m(m, now_ms),
                    vel: m.vel,
                    armed: true,
                }),
        );
        let aircraft = aircraft_guard::guards(&self.obstacles.movers);
        guards.aircraft.extend(aircraft);
        let movers = &self.obstacles.movers;
        if armed || movers.flight.subject.is_none() || movers.flight.over_head {
            return;
        }
        guards.people.extend(
            movers
                .list(now_ms)
                .filter(|m| m.is_person() && movers.bystanders(now_ms).all(|b| b.id != m.id))
                .map(|m| Subject {
                    ne: m.at(now_ms),
                    keep: own_track_keep_m(body, m, now_ms).max(least),
                    vel: m.vel,
                    armed: false,
                }),
        );
    }

    /// A tracked person (the skill's own subject aside) stands inside the
    /// distance the guard keeps from them, at whatever height.
    pub(in crate::core) fn person_near(&self, now_ms: u64) -> bool {
        let Some(pos) = self.pos_ne(now_ms) else {
            return false;
        };
        self.obstacles
            .movers
            .bystanders(now_ms)
            .filter(|m| m.is_person())
            .any(|m| geo::dist(m.at(now_ms), pos) < guard_keep_m(m, now_ms))
    }
}
