//! Mode arbitration, the 10 Hz loop, and the failsafe gates.
//!
//! The only stateful object in the crate. It holds what a safety layer genuinely
//! needs latched - the hard-override dwell and its climb datum, the staleness
//! deadline, the operator directive's expiry - converts geodetic fixes into the
//! local frame the laws work in, and arbitrates.
//!
//! # Precedence, highest first
//!
//! 1. HARD SEPARATION. Engaged on a geometric breach of the hard radius, or when
//!    the closing-rate barrier had to refuse the behaviour layer's command. It
//!    discards the horizontal solution and climbs to a slot-indexed offset.
//! 2. OPERATOR direct command.
//! 3. FORMATION keeping.
//! 4. FLOCKING.
//! 5. HOLD - nothing is driving.
//!
//! A fleet stop ([`crate::fleet`]) stands outside the ladder: while it is latched
//! no layer drives. The vehicle is told to stop for [`STOP_BRAKE`] and then
//! nothing is sent.
//!
//! # Who is followed, and who is only avoided
//!
//! Separation keeps clear of EVERY neighbour: parked, returning, disagreeing or
//! gone silent. The behaviour layers follow only members: airborne, heard now, in
//! the same behaviour and on the same table (the `behaviour` module). Nothing is
//! ever commanded to a vehicle on the ground.
//!
//! # Failsafes
//!
//! This layer adds none and replaces none. ArduPilot's `FS_GCS_ENABLE` /
//! `FS_LONG_ACTN` and the geofence are the backstop and act independently of it.
//! What this layer does is get out of the way: it emits NOTHING unless the swarm
//! is enabled, the vehicle is armed and flying, the FC reports GUIDED, and a
//! neighbour has been heard inside [`crate::NEIGHBOR_STALE`]. A layer with no
//! fresh neighbour data has no basis to fly and hands the vehicle back to the FC.
//!
//! Operator authority is untouched by that gate: a ground-station command
//! reaches the FC through its own path, not through here. The `Operator`
//! precedence level is for a SWARM-level directive (a reposition of this vehicle)
//! being arbitrated against the autonomy layers.

use std::time::{Duration, Instant};

use crate::barrier::{self, BarrierOutcome};
use crate::config::SwarmControlConfig;
use crate::fleet::OrdersInForce;
use crate::flocking::FlockTuning;
use crate::formation::{Formation, FormationName};
use crate::geo::{GeoOrigin, Ned};
use crate::neighbor::NeighborState;
use crate::precedence::ModePrecedence;
use crate::separation::{self, hard_override, HardBreach};
use crate::setpoint::Setpoint;

mod behaviour;
mod types;
use behaviour::Table;
pub use types::{
    ControlOutcome, NeighborFix, OperatorDirective, OwnState, Suppression, SwarmControlCounters,
    SwarmMode,
};

/// Control loop rate. Ten times the 2 Hz beacon rate: the loop runs against
/// dead-reckoned neighbour positions, so the predict/correct split is what lets a
/// 2 Hz beacon drive a 10 Hz controller without a staircase.
pub const CONTROL_HZ: f64 = 10.0;

/// Control loop period.
pub const CONTROL_PERIOD: Duration = Duration::from_millis(100);

/// How long an operator directive stays in force without being re-issued.
///
/// Matched to the neighbour staleness window: a directive whose issuer has gone
/// quiet must not keep outranking the autonomy layers indefinitely.
pub const OPERATOR_DIRECTIVE_TTL: Duration = Duration::from_secs(3);

/// Minimum time the hard override stays engaged once triggered.
///
/// Without it the override chatters at 10 Hz: engaging zeroes the horizontal
/// command, which removes the blocked-closure that triggered it, which releases
/// the override, which lets the behaviour layer close again. One second is long
/// enough for the geometry to actually change.
pub const HARD_DWELL: Duration = Duration::from_secs(1);

/// Proportional gain on an operator reposition, 1/s.
pub const OPERATOR_GAIN: f64 = 1.0;

/// How long a vehicle is told to hold zero velocity once the fleet is stopped or
/// its behaviour layer lets go. Long enough to brake from the speed ceiling; past
/// it the FC, or whoever the operator hands the vehicle to, has it.
pub const STOP_BRAKE: Duration = Duration::from_secs(3);

/// Commands under this magnitude are treated as no command at all while nothing
/// is driving, m/s. Keeps a drone in `hold` genuinely hands-off instead of
/// dribbling millimetre-per-second setpoints at the FC ten times a second.
pub const COMMAND_DEADBAND_MPS: f64 = 0.05;

#[derive(Debug, Clone, Copy)]
struct HardLatch {
    engaged_at: Instant,
    target_alt_m: f64,
    offender: u8,
}

/// The onboard autonomy loop.
pub struct SwarmController {
    enabled: bool,
    mode: SwarmMode,
    /// Whether flocking and formation may move the vehicle at all.
    motion_allowed: bool,
    formation_name: FormationName,
    spacing_m: f64,
    flock: FlockTuning,
    orders: OrdersInForce,
    /// When the stop now in force was first acted on.
    stopped_at: Option<Instant>,
    /// The last tick a behaviour layer or directive drove the vehicle.
    drove_at: Option<Instant>,
    table: Table,
    operator: Option<(OperatorDirective, Instant)>,
    hard: Option<HardLatch>,
    last_heard_at: Option<Instant>,
    precedence: ModePrecedence,
    emergency: bool,
    /// The behaviour this vehicle takes part in now, and its table's hash.
    membership: (SwarmMode, u32),
    counters: SwarmControlCounters,
    /// Reused per tick so the 10 Hz loop never allocates.
    neighbors: Vec<NeighborState>,
    members: Vec<NeighborState>,
}

impl SwarmController {
    /// A controller from the `swarm:` config block.
    pub fn new(cfg: &SwarmControlConfig) -> Self {
        let mut c = Self {
            enabled: false,
            mode: SwarmMode::Hold,
            motion_allowed: false,
            formation_name: FormationName::Line,
            spacing_m: crate::formation::DEFAULT_SPACING_M,
            flock: FlockTuning::default(),
            orders: OrdersInForce::default(),
            stopped_at: None,
            drove_at: None,
            table: Table::default(),
            operator: None,
            hard: None,
            last_heard_at: None,
            precedence: ModePrecedence::Hold,
            emergency: false,
            membership: (SwarmMode::Hold, 0),
            counters: SwarmControlCounters::default(),
            neighbors: Vec::with_capacity(crate::neighbor::MAX_NEAREST),
            members: Vec::with_capacity(crate::neighbor::MAX_NEAREST),
        };
        c.apply_config(cfg);
        c
    }

    /// Re-read the config. Safe to call on a live controller: it never touches a
    /// latch, so a config reload cannot silently disarm the safety layer
    /// mid-engagement.
    pub fn apply_config(&mut self, cfg: &SwarmControlConfig) {
        self.enabled = cfg.enabled;
        self.mode = cfg.swarm_mode();
        self.motion_allowed = cfg.experimental_motion;
        self.flock = cfg.flock_tuning();
        self.formation_name = cfg.formation_name();
        self.spacing_m = cfg.spacing_m();
    }

    /// The configured behaviour mode, flown while no directive is in force.
    pub fn mode(&self) -> SwarmMode {
        self.mode
    }

    /// The formation table last flown.
    pub fn formation(&self) -> &Formation {
        self.table.formation()
    }

    /// The fleet orders in force now. The host refreshes them before every tick;
    /// an expired directive must already be gone from them.
    pub fn set_orders(&mut self, orders: OrdersInForce) {
        self.orders = orders;
    }

    /// The behaviour this vehicle takes part in and the hash of its table, as the
    /// next beacon must report them: `(Hold, 0)` while it takes part in none.
    pub fn membership(&self) -> (SwarmMode, u32) {
        self.membership
    }

    /// Issue a swarm-level operator directive. It expires after
    /// [`OPERATOR_DIRECTIVE_TTL`] unless re-issued.
    pub fn set_operator_directive(&mut self, directive: OperatorDirective, now: Instant) {
        self.operator = Some((directive, now));
    }

    /// Drop any operator directive immediately.
    pub fn clear_operator_directive(&mut self) {
        self.operator = None;
    }

    /// The level actually driving, as of the last tick.
    pub fn precedence(&self) -> ModePrecedence {
        self.precedence
    }

    /// Whether the next beacon should raise status bit 2.
    pub fn emergency(&self) -> bool {
        self.emergency
    }

    /// While the hard override is engaged: the slot that triggered it and the
    /// altitude it is climbing to. Diagnostic only - the arbitration never reads
    /// it back - but it is what turns "emergency" on the operator screen into
    /// "emergency, because of slot 7".
    pub fn hard_latch(&self) -> Option<(u8, f64)> {
        self.hard.map(|l| (l.offender, l.target_alt_m))
    }

    /// A snapshot of the running counters.
    pub fn counters(&self) -> SwarmControlCounters {
        self.counters
    }

    /// One control tick.
    pub fn tick(&mut self, own: &OwnState, fixes: &[NeighborFix], now: Instant) -> ControlOutcome {
        self.membership = (SwarmMode::Hold, 0);
        // Own-state freshness, BEFORE the frame is built.
        //
        // The origin below is anchored on our own fix, and every neighbour is
        // converted into it, so a frozen own position does not empty the picture
        // the way a silent fleet does - it produces a confident, wrong one. The
        // dangerous case is a PARTIAL stall: position stops while heartbeats
        // continue, so armed and guided stay true, lat/lon freeze, and setpoints
        // keep flowing at the full tick rate computed against where the aircraft
        // used to be. That failed open; the neighbour path next to it has always
        // failed closed.
        //
        // Raises the alarm as well as suppressing, matching the not-guided
        // precedent: the operator should see why the layer stood down.
        let fix_stale = own.fix_age.is_none_or(|age| age >= crate::OWN_STATE_STALE);
        if fix_stale {
            self.hard = None;
            return self.suppress(Suppression::OwnStateStale, self.emergency);
        }
        // The altitude datum is mean sea level, which every aircraft shares;
        // heights above home differ by however much their homes do.
        let origin = GeoOrigin::new(own.lat_deg, own.lon_deg, own.alt_msl_m);
        self.neighbors.clear();
        self.neighbors.extend(
            fixes
                .iter()
                .map(|f| f.predict(&origin))
                .filter(|n| n.pos.is_finite() && n.vel.is_finite()),
        );
        // A ghost is not somebody heard: a vehicle whose own receiver died has
        // a table full of them. The first tick starts the clock rather than
        // treating an unstarted swarm as already stale.
        if self.last_heard_at.is_none() || self.neighbors.iter().any(|n| !n.is_ghost()) {
            self.last_heard_at = Some(now);
        }

        if !self.enabled {
            return self.suppress(Suppression::Disabled, false);
        }
        if !own.armed || !own.airborne {
            self.hard = None;
            let why = if own.armed {
                Suppression::Landed
            } else {
                Suppression::NotArmed
            };
            return self.suppress(why, false);
        }
        let sep = self.flock.separation;
        let breach = separation::hard_breach(&self.neighbors, &sep);
        if self.orders.stopped {
            return self.hold_stopped(own, breach.is_some(), now);
        }
        self.stopped_at = None;
        let stale = self
            .last_heard_at
            .is_none_or(|t| now.saturating_duration_since(t) >= crate::NEIGHBOR_STALE);
        if stale {
            // Never fly on stale data. The FC holds; its own failsafes stand.
            self.hard = None;
            return self.suppress(Suppression::NeighborsStale, false);
        }

        let repulsion = separation::repulsion(&self.neighbors, &sep);
        let behaviour = self.behaviour(own, &origin, now);
        let repelled = if behaviour.level == ModePrecedence::Flocking {
            // The flocking law already carries the repulsive term.
            behaviour.command
        } else {
            behaviour.command + repulsion
        };
        let bounded = self.constrain(repelled, own);
        // Escalate on a PIN, never on an ordinary trim: the barrier trims
        // constantly inside a dense lattice, and treating every trim as an
        // emergency freezes the whole fleet in a hold-and-climb.
        self.update_hard_latch(own, now, breach, bounded.pinned_by);

        // The proximity alarm is raised whenever the geometry is breached, even
        // when no setpoint can be emitted: the operator needs to see a near miss
        // regardless of what mode the FC happens to be in.
        self.emergency = breach.is_some() || self.hard.is_some();

        if !own.guided {
            return self.suppress(Suppression::NotGuided, self.emergency);
        }

        if let Some(latch) = self.hard {
            // The behaviour layer's horizontal SOLUTION is abandoned, but the
            // repulsive term is not part of that solution - it is the safety
            // layer's own, and dropping it would leave two pinned vehicles with
            // nothing but residual velocity between them. Horizontal only, so it
            // cannot fight the deterministic climb.
            let escape = repulsion.horizontal() + hard_override(own.alt_rel_m, latch.target_alt_m);
            // The override's own command goes through the barrier too. Its climb is
            // a deconfliction manoeuvre against ONE offender, and a fleet is not a
            // pair: an unconstrained climb is a vehicle flying up into whoever
            // happens to be above it. If every direction is refused the vehicle
            // simply holds, which is the correct floor for a last resort.
            let command = self.constrain(escape, own).command;
            return self.emit(command, ModePrecedence::HardSeparation);
        }

        if behaviour.driving {
            self.drove_at = Some(now);
        } else if bounded.command.norm() < COMMAND_DEADBAND_MPS {
            // A layer that was flying the vehicle stops it before letting go: an
            // autopilot keeps the last velocity it was given for seconds.
            let braking = self
                .drove_at
                .is_some_and(|t| now.saturating_duration_since(t) < STOP_BRAKE);
            if !braking {
                return self.suppress(Suppression::NothingToDo, self.emergency);
            }
        }
        self.emit(bounded.command, behaviour.level)
    }

    /// The stop order: brake for [`STOP_BRAKE`], then leave the vehicle alone.
    /// The proximity alarm stays live throughout.
    fn hold_stopped(&mut self, own: &OwnState, breached: bool, now: Instant) -> ControlOutcome {
        self.hard = None;
        self.emergency = breached;
        let since = *self.stopped_at.get_or_insert(now);
        if own.guided && now.saturating_duration_since(since) < STOP_BRAKE {
            return self.emit(Ned::ZERO, ModePrecedence::Hold);
        }
        self.suppress(Suppression::Stopped, breached)
    }

    fn constrain(&self, command: Ned, own: &OwnState) -> BarrierOutcome {
        barrier::constrain(
            command,
            Ned::new(own.vn, own.ve, own.vd),
            &self.neighbors,
            &self.flock.separation,
            own.brake_mps2,
        )
    }

    fn emit(&mut self, command: Ned, level: ModePrecedence) -> ControlOutcome {
        self.precedence = level;
        self.counters.setpoints_emitted += 1;
        ControlOutcome {
            setpoint: Some(Setpoint::velocity(command)),
            precedence: level,
            emergency: self.emergency,
            suppressed: None,
        }
    }

    /// Engage, hold or release the hard override.
    ///
    /// Two triggers. A GEOMETRIC breach of the hard radius is the literal one. A
    /// PINNED closure - the barrier leaving no usable closing allowance at all
    /// while the behaviour layer still wants to close - is the same condition seen
    /// one step earlier: the horizontal solution has been taken away, which is
    /// precisely when the deterministic vertical rule is the only thing left that
    /// can break the deadlock.
    fn update_hard_latch(
        &mut self,
        own: &OwnState,
        now: Instant,
        breach: Option<HardBreach>,
        pinned_by: Option<u8>,
    ) {
        let trigger = breach
            .map(|b| (b.slot, b.relative_alt_m, b.sender_order))
            .or_else(|| {
                pinned_by.and_then(|slot| {
                    self.neighbors
                        .iter()
                        .find(|n| n.slot == slot)
                        .map(|n| (slot, -n.pos.d, n.sender_order))
                })
            });
        match (self.hard, trigger) {
            (None, Some((offender, relative_alt_m, sender_order))) => {
                self.counters.hard_engagements += 1;
                self.hard = Some(HardLatch {
                    engaged_at: now,
                    // Pinned to the HOLDER's altitude, so re-engagement recomputes
                    // the same number and the pair cannot ratchet each other
                    // upward. See `separation::climb_offset_m`.
                    target_alt_m: separation::hard_climb_target_m(
                        own.alt_rel_m,
                        own.slot,
                        offender,
                        sender_order,
                        relative_alt_m,
                    ),
                    offender,
                });
            }
            (Some(latch), None)
                if now.saturating_duration_since(latch.engaged_at) >= HARD_DWELL =>
            {
                self.hard = None;
            }
            _ => {}
        }
    }

    fn suppress(&mut self, why: Suppression, emergency: bool) -> ControlOutcome {
        self.precedence = ModePrecedence::Hold;
        self.emergency = emergency;
        self.counters.ticks_suppressed += 1;
        ControlOutcome {
            setpoint: None,
            precedence: ModePrecedence::Hold,
            emergency,
            suppressed: Some(why),
        }
    }
}

#[cfg(test)]
mod tests;
