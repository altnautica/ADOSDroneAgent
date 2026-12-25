//! The separation safety layer.
//!
//! Two distinct mechanisms, and conflating them is the bug this module's shape
//! exists to prevent:
//!
//! * A SOFT repulsive potential inside [`SEPARATION_RADIUS_M`], summed over the
//!   `k` nearest neighbours and added to whatever the active behaviour layer
//!   commanded. It shapes the lattice; it does not guarantee anything.
//! * A HARD override inside [`SEPARATION_HARD_M`] that discards the horizontal
//!   solution entirely and commands hold plus a slot-indexed climb. This is the
//!   guarantee, and it outranks every other layer including a direct operator
//!   command.
//!
//! The layer runs whenever the vehicle is armed, regardless of the commanded
//! swarm mode. A drone in `hold` with a neighbour closing on it still gets out
//! of the way.

use std::cmp::Ordering;

use crate::geo::Ned;
use crate::neighbor::{NearestSet, NeighborState};

/// Below this range the soft repulsive term applies.
pub const SEPARATION_RADIUS_M: f64 = 8.0;

/// Below this range the hard override takes the vehicle: hold horizontally,
/// climb to a slot-indexed offset, raise the emergency status bit.
pub const SEPARATION_HARD_M: f64 = 4.0;

/// Soft repulsion gain, m/s per unit of the `(1/d - 1/R)` potential gradient.
pub const SEPARATION_GAIN: f64 = 1.5;

/// How many nearest neighbours the repulsive sum weights.
pub const SEPARATION_NEIGHBORS: usize = 7;

/// Vertical rate the hard override climbs at, m/s.
pub const HARD_CLIMB_RATE_MPS: f64 = 1.0;

/// Altitude offset per fleet slot the hard override climbs to, metres.
///
/// The deconfliction rule is `slot * HARD_CLIMB_STEP_M`: strictly increasing in
/// slot, so two converging drones separate vertically by a rule both compute
/// identically from data both already have. No negotiation, no round trip, and
/// no dependence on which drone noticed first - which is exactly why it is safe
/// to run on a lossy broadcast medium.
pub const HARD_CLIMB_STEP_M: f64 = 0.5;

/// The separation gains, as configured. Defaults are the module constants; a
/// [`crate::config::SeparationConfig`] overrides the two radii.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeparationTuning {
    /// Soft separation radius, metres.
    pub radius_m: f64,
    /// Hard separation floor, metres.
    pub hard_m: f64,
    /// Repulsive gain.
    pub gain: f64,
    /// Neighbours weighted.
    pub neighbors: usize,
}

impl Default for SeparationTuning {
    fn default() -> Self {
        Self {
            radius_m: SEPARATION_RADIUS_M,
            hard_m: SEPARATION_HARD_M,
            gain: SEPARATION_GAIN,
            neighbors: SEPARATION_NEIGHBORS,
        }
    }
}

impl SeparationTuning {
    /// Clamp an operator-supplied pair into a usable ordering.
    ///
    /// A `hard_m` at or above `radius_m` would mean the hard override engages
    /// before the soft term ever gets a chance to act, so the vehicle would jump
    /// straight from unaware to emergency hold. The UI gates edits to these two
    /// behind a confirm because they are the safety layer; this is the belt to
    /// that braces, since a config file can be edited by hand.
    pub fn sanitised(mut self) -> Self {
        if !self.radius_m.is_finite() || self.radius_m <= 0.0 {
            self.radius_m = SEPARATION_RADIUS_M;
        }
        if !self.hard_m.is_finite() || self.hard_m <= 0.0 {
            self.hard_m = SEPARATION_HARD_M;
        }
        if !self.gain.is_finite() || self.gain < 0.0 {
            self.gain = SEPARATION_GAIN;
        }
        if self.hard_m >= self.radius_m {
            self.radius_m = self.hard_m * 2.0;
        }
        if self.neighbors == 0 {
            self.neighbors = SEPARATION_NEIGHBORS;
        }
        self
    }
}

/// The nearest neighbour inside [`SeparationTuning::hard_m`] - the reason the
/// hard override is engaged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HardBreach {
    /// Slot of the breaching neighbour.
    pub slot: u8,
    /// Distance to it, metres.
    pub distance_m: f64,
    /// The offender's altitude offset from this drone, metres UP-positive. Needed
    /// because the climb datum has to be shared between the pair.
    pub relative_alt_m: f64,
    /// This drone's bus sender id compared with the offender's; see
    /// [`NeighborState::sender_order`]. Only consulted when the slots tie.
    pub sender_order: Ordering,
}

/// The soft repulsive velocity contribution, m/s in the local NED frame.
///
/// `SEPARATION_GAIN * (1/d - 1/R)` per neighbour, along the unit vector pointing
/// AWAY from it, summed over the `k` nearest inside `R`. Neighbours at or beyond
/// `R` contribute exactly zero, so the term is continuous at the boundary.
pub fn repulsion(neighbors: &[NeighborState], t: &SeparationTuning) -> Ned {
    let set = NearestSet::build(neighbors, t.radius_m, t.neighbors);
    let inv_r = 1.0 / t.radius_m;
    let mut acc = Ned::ZERO;
    for (i, d) in set.iter() {
        if d >= t.radius_m || d <= f64::EPSILON {
            // At or beyond the radius the potential is zero; at zero range there
            // is no direction to push along and the hard override owns the case.
            continue;
        }
        let magnitude = t.gain * (1.0 / d - inv_r);
        // `pos` points from this drone TO the neighbour, so away is its negation.
        acc = acc + neighbors[i].pos.scale(-magnitude / d);
    }
    acc
}

/// The hard breach, if any: the nearest neighbour inside
/// [`SeparationTuning::hard_m`].
pub fn hard_breach(neighbors: &[NeighborState], t: &SeparationTuning) -> Option<HardBreach> {
    let set = NearestSet::build(neighbors, t.hard_m, 1);
    set.closest().map(|(i, d)| HardBreach {
        slot: neighbors[i].slot,
        distance_m: d,
        // `pos.d` is down-positive, so a neighbour above us has negative `d`.
        relative_alt_m: -neighbors[i].pos.d,
        sender_order: neighbors[i].sender_order,
    })
}

/// Whether this drone is the one of a converging pair that climbs: the LOWER of
/// the two in `(slot, bus sender id)` order.
///
/// Slots are unique in a correctly provisioned fleet, so the slot alone decides.
/// Two drones misprovisioned into one slot tie on it, and a slot-only rule then
/// has both hold and neither separate; the bus sender id breaks the tie. Each side
/// compares the same two ids from opposite ends, so exactly one of them climbs.
/// When either id is unknown (`Ordering::Equal`) the rule cannot pick one and both
/// hold, which is the behaviour of a slot-only rule.
pub fn climbs(own_slot: u8, offender_slot: u8, sender_order: Ordering) -> bool {
    match own_slot.cmp(&offender_slot) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => sender_order == Ordering::Less,
    }
}

/// Altitude this drone climbs above the offender, metres.
///
/// `HARD_CLIMB_STEP_M · (offender_slot − own_slot)` for the lower of the pair (see
/// [`climbs`]), at least one step when the slots tie, and zero for the higher one:
/// of a converging pair, exactly one climbs.
///
/// # Why only one of them climbs
///
/// The rule has to produce a STATIONARY target or it does not terminate. Have
/// both vehicles climb `0.5 · slot` above their own altitude and each
/// re-engagement measures from a height the previous one created: measured, a pair
/// held on a collision course for ninety seconds ratchets almost forty metres
/// into the sky, one 0.5 m step per engagement, and never stops. Have both climb
/// above the higher of the two and the same ratchet appears through the maximum.
///
/// Pinning the climber to the HOLDER's altitude fixes it: the holder is not
/// moving vertically, so `offender_alt + 0.5·Δslot` is the same number on every
/// tick and every re-engagement. The climb happens once and then holds. Both
/// vehicles still compute it from data both already have - the beacon carries the
/// neighbour's slot and altitude - so it is still a deterministic rule needing no
/// negotiation, which is the property that makes it safe on a lossy broadcast.
pub fn climb_offset_m(own_slot: u8, offender_slot: u8, sender_order: Ordering) -> f64 {
    if !climbs(own_slot, offender_slot, sender_order) {
        return 0.0;
    }
    let gap = offender_slot.saturating_sub(own_slot).max(1);
    HARD_CLIMB_STEP_M * gap as f64
}

/// The altitude the hard override climbs to.
///
/// Three cases, and each one exists to kill a specific failure:
///
/// * The HIGHER of the pair holds. Exactly one of a pair manoeuvres, which is
///   what makes the climber's target stationary (see [`climb_offset_m`]).
/// * A lower slot already BELOW its offender holds too. It already has vertical
///   separation; climbing would spend it, and a vehicle that flies UP into the
///   aircraft it is avoiding is worse than one that holds. Measured: without this
///   guard a packed cluster of eight loses a third of its separation floor to
///   climb-throughs.
/// * Otherwise - level with, or above, the offender - climb to
///   [`climb_offset_m`] above the OFFENDER's altitude. Measured from the holder,
///   never from the climber's own rising altitude, so the number is the same on
///   every tick and every re-engagement.
///
/// `offender_relative_alt_m` is the offender's altitude minus this drone's,
/// up-positive, straight off [`HardBreach::relative_alt_m`].
pub fn hard_climb_target_m(
    own_alt_m: f64,
    own_slot: u8,
    offender_slot: u8,
    sender_order: Ordering,
    offender_relative_alt_m: f64,
) -> f64 {
    if !climbs(own_slot, offender_slot, sender_order) || offender_relative_alt_m > 0.0 {
        return own_alt_m;
    }
    own_alt_m + offender_relative_alt_m + climb_offset_m(own_slot, offender_slot, sender_order)
}

/// The hard override's velocity command: no horizontal component at all, and a
/// climb at [`HARD_CLIMB_RATE_MPS`] until `alt_m` reaches `target_alt_m`.
///
/// Down-positive, so a climb is negative. Once the offset is reached the command
/// is a pure zero - the vehicle holds, it does not drift on up.
pub fn hard_override(alt_m: f64, target_alt_m: f64) -> Ned {
    if alt_m >= target_alt_m {
        return Ned::ZERO;
    }
    let remaining = target_alt_m - alt_m;
    // Taper inside the last tick of travel so the vehicle settles on the offset
    // instead of overshooting it at 1 m/s forever.
    let rate = HARD_CLIMB_RATE_MPS.min(remaining);
    Ned::new(0.0, 0.0, -rate)
}

/// Smallest pairwise 3-D distance in a set of positions, metres. `None` for
/// fewer than two positions. Used by the scenario harness to assert the
/// [`SEPARATION_HARD_M`] floor held for a whole run.
pub fn min_pairwise_distance(positions: &[Ned]) -> Option<f64> {
    let mut best: Option<f64> = None;
    for (i, a) in positions.iter().enumerate() {
        for b in &positions[i + 1..] {
            let d = (*a - *b).norm();
            if best.is_none_or(|m| d < m) {
                best = Some(d);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests;
