//! The swarm's other aircraft in the separation guard. Each is a limit of the
//! final limiter as a person is ([`super::mover_guard`]), at the swarm's hard
//! distance, how far it may have flown since its beacon and a little room; and
//! the vehicle neither climbs into one over it nor sinks onto one under it.

use super::subject_guard::Subject;
use super::{room_cap, BRAKE_LAG_S};
use crate::core::Pilot;
use crate::geo;
use crate::obstacles::{Aircraft, Movers};

/// The vertical speeds other aircraft leave ([`Pilot::aircraft_bounds`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct AircraftBounds {
    /// The fastest climb and descent, m/s.
    pub up: f32,
    pub down: f32,
    /// One is under the vehicle, no further than the distance kept from it.
    pub under: bool,
}

/// Whether `a` is near enough in height to a vehicle at down position `d`
/// moving down at `vd` for its distance to be kept.
pub(in crate::core) fn beside(a: &Aircraft, d: f32, vd: f32) -> bool {
    let (gap, closing) = height_gap(a, d, vd);
    gap - closing.max(0.0) * BRAKE_LAG_S <= a.guard_keep_m()
}

/// How far `a` is over or under a vehicle at down position `d`, m, and how
/// fast that shrinks with the vehicle moving down at `vd`, m/s.
fn height_gap(a: &Aircraft, d: f32, vd: f32) -> (f32, f32) {
    if a.d > d {
        (a.d - d, vd - a.vd)
    } else {
        (d - a.d, a.vd - vd)
    }
}

/// The aircraft kept clear of now, as the limiter takes them.
pub(super) fn guards(movers: &Movers) -> impl Iterator<Item = Subject> + '_ {
    movers.beside().map(|a| Subject {
        ne: a.m.ne,
        keep: a.guard_keep_m(),
        vel: a.m.vel,
        armed: true,
    })
}

impl Pilot {
    /// The vertical speeds that keep the vehicle, braking at `a`, from
    /// climbing into an aircraft over it or sinking onto one under it. Only
    /// one inside its horizontal distance counts, less the guard's own room:
    /// held off at that distance, the vehicle may go down beside it.
    pub(super) fn aircraft_bounds(&self, a: f32, now_ms: u64) -> AircraftBounds {
        let mut b = AircraftBounds {
            up: f32::INFINITY,
            down: f32::INFINITY,
            under: false,
        };
        let Some(own) = self.fc.fresh_local(now_ms) else {
            return b;
        };
        let near = |x: &&Aircraft| geo::dist(x.m.ne, [own.n, own.e]) < x.kept_m();
        for x in self.obstacles.movers.aircraft.iter().filter(near) {
            let (gap, closing) = height_gap(x, own.d, own.vd);
            let room = gap - x.guard_keep_m();
            let cap = room_cap(room, closing.max(0.0), a);
            if x.d > own.d {
                // Climbing at the vehicle, it takes its own speed off.
                b.down = b.down.min((cap + x.vd.min(0.0)).max(0.0));
                b.under |= room <= 0.0;
            } else {
                b.up = b.up.min((cap - x.vd.max(0.0)).max(0.0));
            }
        }
        b
    }

    /// An aircraft armed or flying is inside the distance kept from it, at
    /// whatever height: a launch would climb beside it or into it.
    pub(in crate::core) fn aircraft_near(&self, now_ms: u64) -> bool {
        let Some(pos) = self.pos_ne(now_ms) else {
            return false;
        };
        let mut aircraft = self.obstacles.movers.aircraft.iter();
        aircraft.any(|a| a.live && geo::dist(a.m.ne, pos) < a.guard_keep_m())
    }
}
