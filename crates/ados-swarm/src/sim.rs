//! A deterministic point-mass swarm simulator for the four flight-gate scenarios.
//!
//! # Why this exists
//!
//! First flight is gated on software-in-the-loop, with a real autopilot per
//! aircraft. Standing that up is a separate piece of tooling, so the scenarios
//! are additionally reproduced here at the control-law level: same laws, same
//! 10 Hz cadence, same 2 Hz beacon rate with the same wire quantisation and the
//! same dead reckoning, against a first-order velocity plant with an
//! autopilot's acceleration limit instead of a real autopilot. That is enough to falsify a control-law bug, which is what the four
//! scenarios are for; it is NOT a substitute for SITL, and it makes no claim
//! about the autopilot's own attitude loop, its EKF, or its failsafes.
//!
//! Deterministic on purpose: no wall clock, no RNG unless seeded here, so a
//! scenario that passes in CI passes identically on a laptop.

use std::collections::BTreeMap;
use std::time::Instant;

use crate::barrier::DEFAULT_BRAKE_MPS2;
use crate::config::SwarmControlConfig;
use crate::controller::{NeighborFix, OwnState, SwarmController, SwarmMode, CONTROL_PERIOD};
use crate::fleet::{FleetOrders, FleetState, Merged};
use crate::geo::{GeoOrigin, Ned};
use crate::precedence::ModePrecedence;
use crate::separation::min_pairwise_distance;
use crate::status::{STATUS_ARMED, STATUS_EMERGENCY, STATUS_GPS_OK, STATUS_GUIDED};

/// Simulation step, seconds - the control period, so one step is one tick.
pub const SIM_DT: f64 = 0.1;

/// First-order velocity-tracking time constant, seconds. A plausible small
/// multirotor velocity loop; the point is that the plant LAGS the command, which
/// is what turns a marginal safety margin into a breach.
pub const VELOCITY_TAU_S: f64 = 0.3;

/// Control ticks per beacon. 2 Hz beacons against a 10 Hz loop.
pub const BEACON_PERIOD_TICKS: usize = 5;

/// A beacon on the wire, quantised as the frame is.
#[derive(Debug, Clone, Copy)]
struct SimBeacon {
    at_tick: usize,
    lat_e7: i32,
    lon_e7: i32,
    alt_msl_dm: i32,
    vx_cms: i16,
    vy_cms: i16,
    vz_cms: i16,
    status: u8,
    airborne: bool,
    behaviour: SwarmMode,
    table_hash: u32,
}

/// One simulated aircraft.
pub struct SimDrone {
    /// Fleet slot.
    pub slot: u8,
    /// Position, metres NED from the world origin.
    pub pos: Ned,
    /// Velocity, metres/second NED.
    pub vel: Ned,
    /// Height of this drone's own home above the world origin, metres. Every
    /// drone measures its relative altitude from its own.
    pub home_alt_m: f64,
    /// Whether the drone is armed.
    pub armed: bool,
    /// Whether the drone is off the ground. A grounded one never moves.
    pub airborne: bool,
    /// Whether the drone accepts offboard setpoints.
    pub guided: bool,
    /// Killing this stops the drone both transmitting and receiving beacons - the
    /// beacon-loss scenario.
    pub bus_alive: bool,
    /// The most the drone's velocity changes in a second, m/s.
    pub max_accel_mps2: f64,
    /// The fleet orders this drone holds.
    pub fleet: FleetState,
    /// This drone's controller.
    pub controller: SwarmController,
    /// Altitude at spawn, so a scenario can assert a climb.
    pub spawn_alt_m: f64,
    /// Whether the last tick emitted a setpoint. The controller's own counters
    /// aggregate; this is the per-tick view a scenario asserts on.
    pub emitted_last: bool,
}

impl SimDrone {
    /// A drone flying at `pos`, armed and guided.
    pub fn new(slot: u8, pos: Ned, cfg: &SwarmControlConfig) -> Self {
        Self {
            slot,
            pos,
            vel: Ned::ZERO,
            home_alt_m: 0.0,
            armed: true,
            airborne: true,
            guided: true,
            bus_alive: true,
            max_accel_mps2: DEFAULT_BRAKE_MPS2,
            fleet: FleetState::default(),
            controller: SwarmController::new(cfg),
            spawn_alt_m: -pos.d,
            emitted_last: false,
        }
    }

    /// The drone powered on and beaconing on the ground at `pos`, disarmed.
    pub fn parked(slot: u8, pos: Ned, cfg: &SwarmControlConfig) -> Self {
        Self {
            armed: false,
            airborne: false,
            guided: false,
            ..Self::new(slot, pos, cfg)
        }
    }

    /// The drone with its home `home_alt_m` metres above the world origin.
    pub fn with_home_alt(mut self, home_alt_m: f64) -> Self {
        self.home_alt_m = home_alt_m;
        self
    }

    /// Start the drone with velocity `vel`.
    pub fn with_velocity(mut self, vel: Ned) -> Self {
        self.vel = vel;
        self
    }

    /// Altitude relative to the world origin, metres (up-positive).
    pub fn alt_m(&self) -> f64 {
        -self.pos.d
    }

    /// Altitude gained since spawn, metres.
    pub fn climbed_m(&self) -> f64 {
        self.alt_m() - self.spawn_alt_m
    }
}

/// One sampled instant.
#[derive(Debug, Clone, PartialEq)]
pub struct SimSample {
    /// Simulated time, seconds.
    pub t_s: f64,
    /// Smallest pairwise 3-D separation across the whole fleet, metres.
    pub min_pairwise_m: Option<f64>,
    /// Each drone's position.
    pub positions: Vec<(u8, Ned)>,
    /// Each drone's active precedence level.
    pub precedence: Vec<(u8, ModePrecedence)>,
    /// Whether each drone emitted a setpoint on this tick.
    pub emitted: Vec<(u8, bool)>,
    /// How many neighbours each drone heard: ghosts are not counted.
    pub neighbors_seen: Vec<(u8, usize)>,
}

impl SimSample {
    /// Active precedence of `slot`, if present.
    pub fn precedence_of(&self, slot: u8) -> Option<ModePrecedence> {
        self.precedence
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, p)| *p)
    }

    /// Whether `slot` emitted a setpoint this tick.
    pub fn emitted_by(&self, slot: u8) -> bool {
        self.emitted
            .iter()
            .find(|(s, _)| *s == slot)
            .is_some_and(|(_, e)| *e)
    }

    /// Neighbours `slot` saw this tick.
    pub fn neighbors_of(&self, slot: u8) -> usize {
        self.neighbors_seen
            .iter()
            .find(|(s, _)| *s == slot)
            .map_or(0, |(_, n)| *n)
    }
}

/// The whole run.
#[derive(Debug, Clone)]
pub struct SimReport {
    /// Control ticks run.
    pub ticks: usize,
    /// The worst separation seen at ANY sampled instant, metres.
    pub min_pairwise_m: f64,
    /// One sample per tick.
    pub samples: Vec<SimSample>,
}

impl SimReport {
    /// The final sample.
    pub fn last(&self) -> &SimSample {
        self.samples.last().expect("a run has at least one sample")
    }
}

/// The simulated world. Broadcast medium, lossless, so the only reason a drone
/// misses a beacon is that the sender stopped sending.
pub struct SimWorld {
    /// Projection origin.
    pub origin: GeoOrigin,
    /// The simulated drones.
    pub drones: Vec<SimDrone>,
    beacons: BTreeMap<u8, SimBeacon>,
    t0: Instant,
    tick: usize,
}

impl SimWorld {
    /// A world with the given drones.
    pub fn new(origin: GeoOrigin, drones: Vec<SimDrone>) -> Self {
        Self {
            origin,
            drones,
            beacons: BTreeMap::new(),
            t0: Instant::now(),
            tick: 0,
        }
    }

    /// The drone in `slot`.
    pub fn drone(&self, slot: u8) -> Option<&SimDrone> {
        self.drones.iter().find(|d| d.slot == slot)
    }

    /// The drone in `slot`, mutably.
    pub fn drone_mut(&mut self, slot: u8) -> Option<&mut SimDrone> {
        self.drones.iter_mut().find(|d| d.slot == slot)
    }

    /// Simulated time, seconds.
    pub fn t_s(&self) -> f64 {
        self.tick as f64 * SIM_DT
    }

    /// The world clock, in the same `Instant` domain the controllers see. A
    /// scenario that re-issues an operator directive each tick must use this, not
    /// `Instant::now()`, or the directive's TTL is measured against a clock the
    /// simulation is not running on.
    pub fn now(&self) -> Instant {
        self.t0 + CONTROL_PERIOD * self.tick as u32
    }

    /// Deliver `orders` to every drone whose bus is alive, as one broadcast, and
    /// return what each took from it.
    pub fn broadcast(&mut self, orders: &FleetOrders) -> Vec<(u8, Merged)> {
        let now = self.now();
        self.drones
            .iter_mut()
            .filter(|d| d.bus_alive)
            .map(|d| (d.slot, d.fleet.merge(orders, now)))
            .collect()
    }

    /// Advance one control period and return the sample taken BEFORE the plant
    /// moved, so a sample's `min_pairwise_m` is a real instant of the trajectory.
    pub fn step(&mut self) -> SimSample {
        let now = self.t0 + CONTROL_PERIOD * self.tick as u32;

        if self.tick.is_multiple_of(BEACON_PERIOD_TICKS) {
            for d in &self.drones {
                if !d.bus_alive {
                    continue;
                }
                self.beacons.insert(d.slot, self.beacon_of(d));
            }
        }

        // Gather every controller input under immutable borrows first; the
        // mutable tick + plant integration then runs over indices, so no drone
        // observes another drone's post-move state within the same tick.
        let mut inputs: Vec<(OwnState, Vec<NeighborFix>)> = Vec::with_capacity(self.drones.len());
        for d in &self.drones {
            let (lat, lon, _) = self.origin.to_geo(d.pos);
            inputs.push((
                OwnState {
                    slot: d.slot,
                    lat_deg: lat,
                    lon_deg: lon,
                    alt_rel_m: d.alt_m() - d.home_alt_m,
                    alt_msl_m: self.origin.alt_m + d.alt_m(),
                    vn: d.vel.n,
                    ve: d.vel.e,
                    vd: d.vel.d,
                    armed: d.armed,
                    airborne: d.airborne,
                    guided: d.guided,
                    brake_mps2: d.max_accel_mps2,
                    // The simulated plant refreshes every drone's position each
                    // tick by construction, so the fix is always current here.
                    fix_age: Some(std::time::Duration::ZERO),
                },
                if d.bus_alive {
                    self.fixes_for(d.slot)
                } else {
                    Vec::new()
                },
            ));
        }

        let mut sample = SimSample {
            t_s: self.t_s(),
            // Sampled BEFORE the plant moves, so a sample is a real instant of
            // the trajectory rather than the state after integration.
            min_pairwise_m: min_pairwise_distance(
                &self.drones.iter().map(|d| d.pos).collect::<Vec<_>>(),
            ),
            positions: self.drones.iter().map(|d| (d.slot, d.pos)).collect(),
            precedence: Vec::with_capacity(self.drones.len()),
            emitted: Vec::with_capacity(self.drones.len()),
            neighbors_seen: Vec::with_capacity(self.drones.len()),
        };

        let alpha = (SIM_DT / VELOCITY_TAU_S).min(1.0);
        for (i, (own, fixes)) in inputs.iter().enumerate() {
            let orders = self.drones[i].fleet.in_force(now);
            self.drones[i].controller.set_orders(orders);
            let outcome = self.drones[i].controller.tick(own, fixes, now);
            let want = outcome
                .setpoint
                .map(|s| Ned::new(s.vn as f64, s.ve as f64, s.vd as f64))
                // No setpoint means the FC holds: the commanded velocity bleeds
                // off and nothing new is asked for.
                .unwrap_or(Ned::ZERO);
            let d = &mut self.drones[i];
            d.emitted_last = outcome.setpoint.is_some();
            if d.airborne {
                let change = (want - d.vel).scale(alpha);
                d.vel = d.vel + change.clamp_norm(d.max_accel_mps2 * SIM_DT);
            } else {
                d.vel = Ned::ZERO;
            }
            d.pos = d.pos + d.vel.scale(SIM_DT);
            sample.precedence.push((d.slot, outcome.precedence));
            sample.emitted.push((d.slot, outcome.setpoint.is_some()));
            let heard = fixes.iter().filter(|f| f.age < crate::NEIGHBOR_STALE);
            sample.neighbors_seen.push((d.slot, heard.count()));
        }
        self.tick += 1;
        sample
    }

    /// Run `ticks` control periods, sampling every one.
    pub fn run(&mut self, ticks: usize) -> SimReport {
        let mut samples = Vec::with_capacity(ticks);
        let mut min = f64::INFINITY;
        for _ in 0..ticks {
            let s = self.step();
            if let Some(m) = s.min_pairwise_m {
                min = min.min(m);
            }
            samples.push(s);
        }
        SimReport {
            ticks,
            min_pairwise_m: min,
            samples,
        }
    }

    fn beacon_of(&self, d: &SimDrone) -> SimBeacon {
        let (lat, lon, alt) = self.origin.to_geo(d.pos);
        let mut status = STATUS_GPS_OK;
        if d.armed {
            status |= STATUS_ARMED;
        }
        if d.guided {
            status |= STATUS_GUIDED;
        }
        if d.controller.emergency() {
            status |= STATUS_EMERGENCY;
        }
        status |= d.controller.precedence().as_status_bits();
        let (behaviour, table_hash) = d.controller.membership();
        SimBeacon {
            at_tick: self.tick,
            lat_e7: crate::geo::deg_to_e7(lat),
            lon_e7: crate::geo::deg_to_e7(lon),
            alt_msl_dm: (alt * 10.0).round() as i32,
            vx_cms: (d.vel.n * 100.0)
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16,
            vy_cms: (d.vel.e * 100.0)
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16,
            vz_cms: (d.vel.d * 100.0)
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16,
            status,
            airborne: d.airborne,
            behaviour,
            table_hash,
        }
    }

    /// Every neighbour in the table: the last beacon heard and its age, with the
    /// ones [`crate::neighbor::retained`] drops left out, exactly as a transport's
    /// table serves them.
    fn fixes_for(&self, slot: u8) -> Vec<NeighborFix> {
        self.beacons
            .iter()
            .filter(|(s, _)| **s != slot)
            .filter_map(|(s, b)| {
                let age = CONTROL_PERIOD * self.tick.saturating_sub(b.at_tick) as u32;
                crate::neighbor::retained(b.airborne, age).then(|| NeighborFix {
                    slot: *s,
                    lat_deg: crate::geo::e7_to_deg(b.lat_e7),
                    lon_deg: crate::geo::e7_to_deg(b.lon_e7),
                    alt_msl_m: b.alt_msl_dm as f64 / 10.0,
                    vn: b.vx_cms as f64 / 100.0,
                    ve: b.vy_cms as f64 / 100.0,
                    vd: b.vz_cms as f64 / 100.0,
                    status: b.status,
                    // Every simulated drone owns a distinct slot, so the tie-break
                    // never decides anything here.
                    sender_order: std::cmp::Ordering::Equal,
                    age,
                    airborne: b.airborne,
                    behaviour: b.behaviour,
                    table_hash: b.table_hash,
                })
            })
            .collect()
    }
}

/// A tiny deterministic PRNG so a "random start" is reproducible. xorshift64*.
pub struct Rng(u64);

impl Rng {
    /// A generator seeded with `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    /// The next pseudo-random value.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `[-1, 1]`.
    pub fn signed_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    }
}

#[cfg(test)]
mod tests;
