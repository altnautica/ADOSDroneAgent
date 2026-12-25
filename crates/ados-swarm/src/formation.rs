//! Named formations.
//!
//! A formation is a table of per-slot offsets in a local NED frame. The five
//! built-ins are GENERATED from a slot set rather than stored, so any fleet size
//! from 1 to 24 is valid.
//!
//! The shape hangs on an anchor every member works out for itself from the
//! members it follows ([`anchor_position`]), and travels to a commanded goal
//! when there is one. That only holds together while every member uses the SAME
//! table, so each publishes a [`table_hash`] and the controller flies no
//! formation while a member it follows publishes another.
//!
//! The five names are a CLOSED set, so an operator interface can offer them as
//! a fixed list and every value it can send is one this crate understands.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::controller::SwarmMode;
use crate::fleet::SlotSet;
use crate::geo::Ned;
use crate::neighbor::NeighborState;

/// Proportional gain on the formation position error, 1/s.
pub const FORMATION_GAIN: f64 = 1.0;

/// Default spacing between formation stations, metres (`swarm.default_spacing`).
pub const DEFAULT_SPACING_M: f64 = 10.0;

/// Share of the cruise speed the group travels to its goal at. The rest is left
/// for each member to keep its station on the way.
pub const TRAVEL_SHARE: f64 = 0.6;

/// How many of the formation's own diameters out a fleet member may be and
/// still be averaged into the anchor.
///
/// Four is generous: a member four formation-widths from us is still forming
/// up, and pulling the anchor toward it is the whole point of the law. What the
/// gate is for is the fix that is not a MEASUREMENT at all - see
/// [`anchor_position`].
pub const ANCHOR_RANGE_SLACK: f64 = 4.0;

/// Floor under the anchor's range gate, metres.
///
/// A tight formation has a small diameter, so the slack alone would gate a
/// legitimately out-of-station member out of the anchor and stall the fleet
/// short of its shape. This floor keeps the gate wide enough to be invisible to
/// every real geometry - it is six times the flocking radius - while still
/// four orders of magnitude below the distance a bogus fix lands at.
pub const ANCHOR_RANGE_MIN_M: f64 = 200.0;

/// The five built-in formation shapes. Closed by design; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FormationName {
    /// Abreast, along east.
    #[default]
    Line,
    /// Single file, along north, lowest slot leading.
    Column,
    /// A V with the lowest slot at the apex.
    Wedge,
    /// A row-major block, `ceil(sqrt(n))` wide.
    Grid,
    /// Evenly spaced on a ring sized so adjacent stations are one spacing apart.
    Circle,
}

impl FormationName {
    /// Every formation, in a fixed order.
    pub const ALL: [Self; 5] = [
        Self::Line,
        Self::Column,
        Self::Wedge,
        Self::Grid,
        Self::Circle,
    ];

    /// The stable wire string for this formation.
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Column => "column",
            Self::Wedge => "wedge",
            Self::Grid => "grid",
            Self::Circle => "circle",
        }
    }

    /// Parse the config value. An unrecognised name falls back to `line` - the
    /// same default the config model carries, so a hand-edited typo flies the
    /// documented default instead of refusing to form up at all.
    pub fn from_wire(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "column" => Self::Column,
            "wedge" => Self::Wedge,
            "grid" => Self::Grid,
            "circle" => Self::Circle,
            _ => Self::Line,
        }
    }

    /// The stable one-byte wire code for this formation.
    pub const fn as_code(self) -> u8 {
        match self {
            Self::Line => 0,
            Self::Column => 1,
            Self::Wedge => 2,
            Self::Grid => 3,
            Self::Circle => 4,
        }
    }

    /// The formation with this wire code, if there is one.
    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|n| n.as_code() == code)
    }
}

/// A short hash of everything that decides which table a member flies: the
/// behaviour, the shape and its spacing, the slot set, and the epoch of the
/// directive it comes from (0 for the configured behaviour). Never 0, which a
/// node that takes part in nothing publishes.
///
/// 32-bit FNV-1a over a fixed byte layout, so two builds agree on it.
pub fn table_hash(
    mode: SwarmMode,
    name: FormationName,
    spacing_m: f64,
    slots: SlotSet,
    epoch: u32,
) -> u32 {
    let spacing_cm = (spacing_m * 100.0).round() as u32;
    let mut h = 0x811c_9dc5u32;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h = (h ^ u32::from(*b)).wrapping_mul(0x0100_0193);
        }
    };
    eat(&[mode.as_code(), name.as_code()]);
    eat(&spacing_cm.to_le_bytes());
    eat(&slots.bits().to_le_bytes());
    eat(&epoch.to_le_bytes());
    h.max(1)
}

/// A named formation: shape and the per-slot station offsets in metres north /
/// east / down of its anchor.
#[derive(Debug, Clone, PartialEq)]
pub struct Formation {
    /// Formation name.
    pub name: String,
    /// Per-slot offsets, metres NED.
    pub offsets: BTreeMap<u8, [f32; 3]>,
}

impl Formation {
    /// Generate a built-in shape over `slots` at `spacing_m`.
    ///
    /// Every shape is translated so its centroid is the origin: the anchor of a
    /// complete fleet is its centroid.
    pub fn built_in(name: FormationName, slots: &[u8], spacing_m: f64) -> Self {
        let spacing = if spacing_m.is_finite() && spacing_m > 0.0 {
            spacing_m
        } else {
            DEFAULT_SPACING_M
        };
        let mut ordered: Vec<u8> = slots.to_vec();
        ordered.sort_unstable();
        ordered.dedup();

        let n = ordered.len();
        let mut raw: Vec<(f64, f64)> = Vec::with_capacity(n);
        let mid = if n > 1 { (n - 1) as f64 / 2.0 } else { 0.0 };
        for i in 0..n {
            let f = i as f64;
            raw.push(match name {
                FormationName::Line => (0.0, (f - mid) * spacing),
                FormationName::Column => ((mid - f) * spacing, 0.0),
                FormationName::Wedge => {
                    if i == 0 {
                        (0.0, 0.0)
                    } else {
                        let rank = i.div_ceil(2) as f64;
                        let side = if i.is_multiple_of(2) { -1.0 } else { 1.0 };
                        (-rank * spacing, side * rank * spacing)
                    }
                }
                FormationName::Grid => {
                    let cols = grid_columns(n);
                    let row = (i / cols) as f64;
                    let col = (i % cols) as f64;
                    (-row * spacing, col * spacing)
                }
                FormationName::Circle => {
                    if n < 2 {
                        (0.0, 0.0)
                    } else {
                        // Radius chosen so the chord between adjacent stations is
                        // exactly `spacing`, for every n. A naive
                        // `spacing * n / 2pi` collapses to 0.64 spacing at n = 2.
                        let r = spacing / (2.0 * (std::f64::consts::PI / n as f64).sin());
                        let theta = std::f64::consts::TAU * f / n as f64;
                        (r * theta.cos(), r * theta.sin())
                    }
                }
            });
        }

        let (mut cn, mut ce) = (0.0, 0.0);
        for (a, b) in &raw {
            cn += a;
            ce += b;
        }
        if n > 0 {
            cn /= n as f64;
            ce /= n as f64;
        }

        Self {
            name: name.as_wire().to_string(),
            offsets: ordered
                .into_iter()
                .zip(raw)
                .map(|(slot, (a, b))| (slot, [(a - cn) as f32, (b - ce) as f32, 0.0]))
                .collect(),
        }
    }

    /// This drone's station offset, if the table covers its slot.
    pub fn station(&self, slot: u8) -> Option<Ned> {
        self.offsets
            .get(&slot)
            .map(|o| Ned::new(o[0] as f64, o[1] as f64, o[2] as f64))
    }

    /// How far from this drone a fleet member may be and still resolve the
    /// anchor, metres.
    ///
    /// Derived from the table rather than configured, so it scales with spacing
    /// and fleet size automatically and there is no second number to keep in
    /// step with the shape. Two stations are at most one diameter apart, so
    /// `SLACK` diameters covers a fleet still converging onto the shape.
    pub fn anchor_range_m(&self) -> f64 {
        let mut max_sq = 0.0f64;
        for o in self.offsets.values() {
            let r_sq = (o[0] as f64).powi(2) + (o[1] as f64).powi(2) + (o[2] as f64).powi(2);
            if r_sq.is_finite() && r_sq > max_sq {
                max_sq = r_sq;
            }
        }
        (2.0 * max_sq.sqrt() * ANCHOR_RANGE_SLACK).max(ANCHOR_RANGE_MIN_M)
    }
}

/// Grid width: `ceil(sqrt(n))`, at least 1.
fn grid_columns(n: usize) -> usize {
    if n <= 1 {
        return 1;
    }
    let mut c = (n as f64).sqrt().ceil() as usize;
    while c * c < n {
        c += 1;
    }
    c.max(1)
}

/// The anchor's position in the local NED frame (this drone at the origin).
///
/// Every member implies an anchor: its position less its station. The anchor is
/// the mean of this drone's own (`-station`) and that of each member followed
/// whose fix is inside [`Formation::anchor_range_m`]. Averaging what each member
/// implies, rather than bare positions, is what keeps the group from drifting
/// when somebody is missing: with a bare centroid, a table that includes a slot
/// nobody hears has offsets that no longer cancel over the members averaged, and
/// the whole group flies off at their mean.
///
/// `members` are the neighbours to FOLLOW: airborne, heard now and on the same
/// table. A parked or returning aircraft among them would pull the group down to
/// it; the caller leaves those out ([`crate::controller`]).
///
/// # Why it needs a range gate at all
///
/// This is the only law in the crate that weights every member: the flocking
/// terms, the repulsive term and the closing-rate barrier all build a
/// [`crate::neighbor::NearestSet`] first, so an implausible fix falls out of
/// each of them on range. Ungated, one member beaconing the no-fix placeholder
/// position - a real geodetic point thousands of kilometres from any operating
/// site - moves the anchor by `distance / (N + 1)` metres, which saturates
/// [`crate::setpoint::MAX_COMMAND_SPEED_MPS`] for every drone in the fleet at
/// once. The closing-rate barrier cannot catch it either: it caps closure on
/// in-range neighbours and passes a command aimed at empty space straight
/// through. The host adapter that parses neighbour fixes skips such a row; this
/// gate is the backstop for any other producer.
pub fn anchor_position(formation: &Formation, station: Ned, members: &[NeighborState]) -> Ned {
    let radius_m = formation.anchor_range_m();
    let mut sum = Ned::ZERO - station;
    let mut used = 1usize;
    for n in members {
        let Some(theirs) = formation.station(n.slot) else {
            continue;
        };
        if n.is_within(radius_m) {
            sum = sum + (n.pos - theirs);
            used += 1;
        }
    }
    // Divide by what was actually summed, never by the table length: a member
    // left out but counted would bias the anchor toward this drone.
    sum.scale(1.0 / used as f64)
}

/// The formation-keeping velocity command, m/s NED, or `None` when this drone
/// has no station in the table.
///
/// The shape comes first and travels as one: each member closes its own station
/// error against the anchor the members imply, and on top all of them move
/// toward `goal` (the commanded anchor, as a local offset) at the same velocity,
/// at most [`TRAVEL_SHARE`] of `cruise`.
pub fn command(
    formation: &Formation,
    own_slot: u8,
    members: &[NeighborState],
    goal: Option<Ned>,
    gain: f64,
    cruise: f64,
) -> Option<Ned> {
    let station = formation.station(own_slot)?;
    let anchor = anchor_position(formation, station, members);
    // Own position is the frame origin, so the error IS anchor + station.
    let shape = (anchor + station).scale(gain);
    let travel = goal.map_or(Ned::ZERO, |g| {
        (g - anchor).scale(gain).clamp_norm(cruise * TRAVEL_SHARE)
    });
    Some((shape + travel).clamp_norm(cruise))
}

#[cfg(test)]
mod tests;
