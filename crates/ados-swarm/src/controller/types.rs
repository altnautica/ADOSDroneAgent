//! The controller's public data types: modes, directives, own and neighbour
//! state, and what one tick produced.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::geo::{GeoOrigin, Ned};
use crate::neighbor::NeighborState;
use crate::precedence::ModePrecedence;
use crate::setpoint::Setpoint;

/// The operator-commandable behaviour mode (`swarm.mode`).
///
/// `hard-separation` and `operator` are deliberately absent: those are precedence
/// levels the arbitration DERIVES, not modes anybody can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SwarmMode {
    #[default]
    /// No behaviour layer is driving.
    Hold,
    /// Flocking drives the vehicle.
    Flocking,
    /// A named formation drives the vehicle.
    Formation,
}

impl SwarmMode {
    /// The stable wire string for this mode.
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Hold => "hold",
            Self::Flocking => "flocking",
            Self::Formation => "formation",
        }
    }

    /// Parse `swarm.mode`. Anything unrecognised is `hold` - an unknown mode must
    /// never fly - and so are flocking and formation unless
    /// `experimental_motion` (`swarm.experimental_motion`) is set.
    pub fn from_wire(s: &str, experimental_motion: bool) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "flocking" if experimental_motion => Self::Flocking,
            "formation" if experimental_motion => Self::Formation,
            _ => Self::Hold,
        }
    }

    /// The stable one-byte wire code for this mode.
    pub const fn as_code(self) -> u8 {
        match self {
            Self::Hold => 0,
            Self::Flocking => 1,
            Self::Formation => 2,
        }
    }

    /// The mode with this wire code, if there is one.
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Hold),
            1 => Some(Self::Flocking),
            2 => Some(Self::Formation),
            _ => None,
        }
    }
}

/// A swarm-level operator directive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OperatorDirective {
    /// Reposition to a geodetic point.
    Goto {
        /// Target latitude, degrees.
        lat_deg: f64,
        /// Target longitude, degrees.
        lon_deg: f64,
        /// Target altitude above mean sea level, metres.
        alt_msl_m: f64,
    },
    /// Stop where you are.
    Hold,
}

/// This drone's own state, as the host already holds it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OwnState {
    /// This drone's fleet slot.
    pub slot: u8,
    /// Latitude, degrees.
    pub lat_deg: f64,
    /// Longitude, degrees.
    pub lon_deg: f64,
    /// Altitude relative to home, metres - the frame every setpoint uses.
    pub alt_rel_m: f64,
    /// Altitude above mean sea level, metres - the frame neighbours are
    /// compared in. Heights above home are not comparable: every aircraft has its
    /// own home.
    pub alt_msl_m: f64,
    /// Velocity north, metres/second.
    pub vn: f64,
    /// Velocity east, metres/second.
    pub ve: f64,
    /// Velocity down, metres/second.
    pub vd: f64,
    /// Whether the flight controller reports armed.
    pub armed: bool,
    /// Whether the vehicle is off the ground ([`crate::status::airborne`]).
    /// Nothing is commanded on the ground.
    pub airborne: bool,
    /// Whether the FC reports GUIDED. No setpoint is emitted otherwise.
    pub guided: bool,
    /// How hard the autopilot lets the vehicle brake, m/s². Outside
    /// [`crate::barrier::BRAKE_RANGE_MPS2`] it is clamped; not a number reads as
    /// the default.
    pub brake_mps2: f64,
    /// How long ago the POSITION above was last refreshed by the flight
    /// controller.
    ///
    /// Not the age of the last message of any kind: a heartbeat keeps arriving
    /// long after a position stops, and that is exactly the case this exists to
    /// catch. `None` means no position has ever been seen, treated as
    /// infinitely stale.
    pub fix_age: Option<Duration>,
}

impl Default for OwnState {
    fn default() -> Self {
        Self {
            slot: 1,
            lat_deg: 0.0,
            lon_deg: 0.0,
            alt_rel_m: 0.0,
            alt_msl_m: 0.0,
            vn: 0.0,
            ve: 0.0,
            vd: 0.0,
            armed: false,
            airborne: false,
            guided: false,
            brake_mps2: crate::barrier::DEFAULT_BRAKE_MPS2,
            fix_age: None,
        }
    }
}

/// A neighbour straight off the table: its last beacon, geodetic, and how old
/// that is. The controller predicts where it is now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeighborFix {
    /// The neighbour's fleet slot.
    pub slot: u8,
    /// Latitude, degrees.
    pub lat_deg: f64,
    /// Longitude, degrees.
    pub lon_deg: f64,
    /// Altitude above mean sea level, metres.
    pub alt_msl_m: f64,
    /// Velocity north, metres/second.
    pub vn: f64,
    /// Velocity east, metres/second.
    pub ve: f64,
    /// Down-positive, MAVLink convention: a climbing neighbour is negative.
    pub vd: f64,
    /// The beacon status byte verbatim (see [`crate::status`]).
    pub status: u8,
    /// This drone's bus sender id compared with the neighbour's
    /// (`own.cmp(&neighbour)`), `Equal` when either is unknown. Breaks the hard
    /// override's tie when two drones share a slot.
    pub sender_order: std::cmp::Ordering,
    /// How long ago the beacon was measured. From [`crate::NEIGHBOR_STALE`] on
    /// the neighbour is a ghost: kept clear of, never followed.
    pub age: Duration,
    /// Off the ground, by its own report.
    pub airborne: bool,
    /// The behaviour it takes part in, by its own report.
    pub behaviour: SwarmMode,
    /// The hash of the table it flies, 0 for none.
    pub table_hash: u32,
}

impl NeighborFix {
    /// This neighbour now, in the local frame of `origin` (altitudes above mean
    /// sea level): its last beacon carried forward at the velocity it reported.
    /// A ghost is held where that prediction ends, since an aircraft that hears
    /// nobody stops.
    pub fn predict(&self, origin: &GeoOrigin) -> NeighborState {
        let vel = Ned::new(self.vn, self.ve, self.vd);
        let ahead = self.age.min(crate::NEIGHBOR_STALE).as_secs_f64();
        let pos = origin.to_ned(self.lat_deg, self.lon_deg, self.alt_msl_m) + vel.scale(ahead);
        let ghost = self.age >= crate::NEIGHBOR_STALE;
        let vel = if ghost { Ned::ZERO } else { vel };
        NeighborState::new(self.slot, pos, vel, self.status)
            .with_sender_order(self.sender_order)
            .with_age(self.age.as_secs_f64())
            .with_membership(self.airborne, self.behaviour, self.table_hash)
    }
}

/// Why a tick emitted nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suppression {
    /// `swarm.enabled` is false.
    Disabled,
    /// The fleet is stopped, and the vehicle has been told to stop.
    Stopped,
    /// The vehicle is on the ground.
    Landed,
    /// No neighbour has been heard for [`crate::NEIGHBOR_STALE`].
    NeighborsStale,
    /// The vehicle is not armed.
    NotArmed,
    /// The FC is not in GUIDED.
    NotGuided,
    /// This drone's OWN position has not been refreshed inside
    /// [`crate::OWN_STATE_STALE`].
    ///
    /// Distinct from [`Suppression::NeighborsStale`], which is about what the
    /// fleet is saying. This one is about what we know of ourselves, and it is
    /// the more dangerous of the two: every neighbour's relative position is
    /// computed in a frame anchored on our own fix, so a frozen own position
    /// silently corrupts the whole picture rather than emptying it.
    OwnStateStale,
    /// Nothing is driving and the safety term has nothing to say.
    NothingToDo,
}

/// One tick's result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlOutcome {
    /// The command to send this tick, if any.
    pub setpoint: Option<Setpoint>,
    /// The level ACTUALLY driving, which is what rides beacon status bits 5..7.
    pub precedence: ModePrecedence,
    /// Whether beacon status bit 2 should be raised on the next beacon.
    pub emergency: bool,
    /// Why nothing was sent, when `setpoint` is `None`.
    pub suppressed: Option<Suppression>,
}

/// Cheap counters for the status snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SwarmControlCounters {
    /// Setpoints emitted since start.
    pub setpoints_emitted: u64,
    /// Ticks on which output was suppressed.
    pub ticks_suppressed: u64,
    /// Times the hard-separation override engaged.
    pub hard_engagements: u64,
}
