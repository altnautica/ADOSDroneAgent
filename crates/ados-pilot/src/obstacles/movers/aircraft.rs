//! The swarm's other aircraft as movers. Their places come from their own
//! beacons, not from a sensor here, so nothing is tracked: the pilot rebuilds
//! the list every tick from the newest neighbour table, which ages them and
//! drops the ones gone for good ([`ados_swarm::SwarmTable::fixes`]).

use ados_protocol::pilot::{MoverKind, MoverSource, TrackedMover};

use super::{Mover, Movers};
use crate::geo::{self, V2};

/// The published id of slot 0; a neighbour's is its slot past it, clear of
/// the ids the tracks count up from 1.
const ID_BASE: u32 = 1_000_000;

/// Room kept past an aircraft's hard distance and uncertainty, m: the FC's
/// tracking error and what the table's delivery adds to its age.
const ROOM_M: f32 = 0.3;

/// One other aircraft now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aircraft {
    /// Its horizontal place, velocity and uncertainty at this tick.
    pub m: Mover,
    /// Its down position, local NED, m.
    pub d: f32,
    /// Its down velocity, m/s.
    pub vd: f32,
    /// How long ago it was heard, ms.
    pub age_ms: u64,
    /// Armed or off the ground.
    pub live: bool,
    /// Near enough in height that its horizontal distance is kept.
    pub beside: bool,
}

/// A neighbour as its beacon places it in the FC's local frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Heard {
    pub slot: u8,
    pub ned: [f32; 3],
    pub vel: [f32; 3],
    /// How far it may be from `ned`, m.
    pub uncertainty_m: f32,
    pub age_ms: u64,
    pub live: bool,
}

impl Aircraft {
    /// `h` at `now_ms`, never flown nearer than `hard_m`; not yet judged for
    /// height.
    pub fn new(h: &Heard, hard_m: f32, now_ms: u64) -> Self {
        Self {
            m: Mover {
                id: ID_BASE + u32::from(h.slot),
                kind: MoverKind::Aircraft,
                source: MoverSource::Swarm,
                ne: [h.ned[0], h.ned[1]],
                vel: [h.vel[0], h.vel[1]],
                sigma_m: h.uncertainty_m,
                seen_ms: now_ms,
                hard_m,
            },
            d: h.ned[2],
            vd: h.vel[2],
            age_ms: h.age_ms,
            live: h.live,
            beside: false,
        }
    }

    /// The distance it must never be nearer than, wherever it has flown since
    /// its beacon, m.
    pub fn kept_m(&self) -> f32 {
        self.m.hard_m + self.m.sigma_m
    }

    /// The distance the separation guard keeps from it, m.
    pub fn guard_keep_m(&self) -> f32 {
        self.kept_m() + ROOM_M
    }

    /// The published form, with the age of its beacon.
    fn tracked(&self, now_ms: u64) -> TrackedMover {
        let mut t = self.m.tracked(now_ms);
        t.age_ms = self.age_ms;
        t
    }
}

impl Movers {
    /// The aircraft near enough in height to be kept clear of horizontally.
    pub fn beside(&self) -> impl Iterator<Item = &Aircraft> {
        self.aircraft.iter().filter(|a| a.beside)
    }

    /// Every mover as published at `now_ms`.
    pub fn wire(&self, now_ms: u64) -> Vec<TrackedMover> {
        self.list(now_ms)
            .map(|m| m.tracked(now_ms))
            .chain(self.aircraft.iter().map(|a| a.tracked(now_ms)))
            .collect()
    }

    /// The aircraft move with a step `d` of the FC's local frame.
    pub(super) fn shift_aircraft(&mut self, d: V2) {
        for a in &mut self.aircraft {
            a.m.ne = geo::add(a.m.ne, d);
        }
    }

    /// A scan cluster at `at` is an aircraft the swarm already names.
    pub(super) fn is_aircraft(&self, at: V2) -> bool {
        self.beside()
            .any(|a| geo::dist(a.m.ne, at) <= super::SAME_M)
    }
}
