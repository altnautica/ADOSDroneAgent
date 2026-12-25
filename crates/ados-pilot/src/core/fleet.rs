//! The swarm as the pilot sees it: the other aircraft it keeps clear of
//! whoever owns motion, the return height the fleet gives its slot, and the
//! velocity goals of the router's swarm layer, each answered.

use std::time::Duration;

use ados_protocol::pilot::{ActionResult, Owner, PlaceClass, VehicleClass, SWARM_GOAL_OP};
use ados_swarm::{GeoOrigin, NeighborFix};

use super::control::aircraft_beside;
use super::{Pilot, Reply};
use crate::fleet_feed::FleetFrame;
use crate::obstacles::{Aircraft, Heard};

/// On the ground, a bus silent this long means the vehicle is in no swarm any
/// more, ms.
const GONE_MS: u64 = 10_000;
/// A swarm goal yields to the operator's sticks past this deflection.
const STICK_AXIS: f32 = 0.3;

/// A swarm velocity goal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwarmGoal {
    pub vel: [f32; 3],
    pub yaw: Option<f32>,
    pub at_ms: u64,
}

/// What the pilot keeps of the fleet.
#[derive(Debug, Default)]
pub(super) struct Fleet {
    /// The newest table and when it arrived.
    frame: Option<(FleetFrame, u64)>,
    /// The return height of this node's slot, m above home: as the last table
    /// on the ground gave it, or the first one heard in flight.
    layer_m: Option<f32>,
    /// The table's neighbours, reused every tick.
    fixes: Vec<NeighborFix>,
}

impl Pilot {
    /// A neighbour table from the swarm bus.
    pub fn on_fleet(&mut self, f: FleetFrame, now_ms: u64) {
        let layer = f.table.own.and_then(|o| o.return_layer_m);
        if !self.fc.armed || self.fleet.layer_m.is_none() {
            self.fleet.layer_m = layer.map(|m| m as f32).filter(|m| m.is_finite());
        }
        self.fleet.frame = Some((f, now_ms));
    }

    /// Every tick, before anything flies: where each aircraft of the fleet is
    /// now, and whether it is near enough in height for its distance to be
    /// kept. The table ages them: a silent one is kept off ever further, until
    /// it is dropped.
    pub(super) fn fleet_tick(&mut self, now_ms: u64) {
        let aircraft = &mut self.obstacles.movers.aircraft;
        aircraft.clear();
        let Some((f, at_ms)) = &self.fleet.frame else {
            return;
        };
        let held_ms = now_ms.saturating_sub(*at_ms);
        if !self.fc.armed && held_ms > GONE_MS {
            self.fleet.layer_m = None;
        }
        let (Some(anchor), Some(own)) = (self.fc.geo_anchor, self.fc.fresh_local(now_ms)) else {
            return;
        };
        f.table
            .fixes(Duration::from_millis(held_ms), &mut self.fleet.fixes);
        let origin = GeoOrigin::new(anchor.lat, anchor.lon, anchor.alt_msl_m);
        aircraft.extend(self.fleet.fixes.iter().map(|fix| {
            let s = fix.predict(&origin);
            let [n, e, d] = anchor.ned;
            let heard = Heard {
                slot: s.slot,
                ned: [n + s.pos.n as f32, e + s.pos.e as f32, d + s.pos.d as f32],
                vel: [s.vel.n as f32, s.vel.e as f32, s.vel.d as f32],
                uncertainty_m: s.uncertainty_m() as f32,
                age_ms: fix.age.as_millis() as u64,
                live: s.armed() || s.airborne,
            };
            let mut a = Aircraft::new(&heard, f.hard_m, now_ms);
            a.beside = aircraft_beside(&a, own.d, own.vd);
            a
        }));
    }

    /// The return height of this node's slot, m above home, inside the
    /// operator's ceiling. `None` outside a swarm, on a vehicle the pilot does
    /// not fly, and in a confined place, where the only way back is the one
    /// flown out.
    pub fn return_layer_m(&self) -> Option<f32> {
        let ceiling = self.settings.pilot.max_alt();
        self.fleet
            .layer_m
            .filter(|_| {
                self.flies_setpoints() && self.settings.pilot.place_class != PlaceClass::Confined
            })
            .map(|m| m.min(ceiling))
    }

    /// The operator gives the vehicle back to the swarm after taking it: its
    /// next goal flies.
    pub(super) fn swarm_resume(&mut self) -> Result<(), String> {
        if !self.fc.armed {
            return Err("disarmed".into());
        }
        self.landing = false;
        self.swarm_resumed = true;
        Ok(())
    }

    /// The operator took the vehicle and has not given it back to the swarm.
    fn swarm_held(&self) -> bool {
        self.operator_took_ms.is_some() && !self.swarm_resumed
    }

    /// The router's swarm layer asks for a velocity. The answer tells it
    /// whether the vehicle flies it, so the fleet is never told of a behaviour
    /// the pilot refuses.
    pub(super) fn answer_swarm(&mut self, g: SwarmGoal) -> Reply {
        let err = self.on_swarm(g).err();
        Reply::Action(ActionResult {
            name: SWARM_GOAL_OP.into(),
            id: None,
            ok: err.is_none(),
            err: err.map(Into::into),
        })
    }

    fn on_swarm(&mut self, g: SwarmGoal) -> Result<(), &'static str> {
        if !self.fc.linked(g.at_ms) {
            return Err("no_fc");
        }
        if !self.fc.armed {
            return Err("disarmed");
        }
        if let Some(err) = self.fc.unflown() {
            return Err(err);
        }
        if self.fc.vehicle_class() != VehicleClass::Multirotor {
            return Err("vehicle_class");
        }
        if self.swarm_held() {
            return Err("operator_hold");
        }
        if self.fc_returns_or_lands() || self.landing {
            return Err("failsafe");
        }
        if !self.in_guided() {
            return Err("not_guided");
        }
        if self.obstacle_data_stale(g.at_ms) {
            return Err("obstacle_data_stale");
        }
        if self.position_unverified(g.at_ms).is_some() {
            return Err("position_unverified");
        }
        let idle = |a: &f32| a.abs() < STICK_AXIS;
        match self.owner() {
            Owner::Pilot if self.sessions.effective_axes().iter().all(idle) => {
                self.set_owner(Owner::Swarm, "swarm");
            }
            Owner::Swarm => {}
            _ => return Err("busy"),
        }
        self.swarm = Some(g);
        Ok(())
    }
}
