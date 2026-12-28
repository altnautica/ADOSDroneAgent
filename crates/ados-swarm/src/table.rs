//! The neighbour table as one node publishes it to its own processes and to an
//! operator's screen, and how a control loop reads it back.
//!
//! One serde record on both sides of the wire, so a producer and a consumer
//! cannot disagree about a key. A reading the producer does not have is `null`,
//! never a plausible number: a beacon without a GPS fix carries a placeholder
//! position, and published as one it would put an aircraft at 0°N 0°E.
//!
//! Two readings follow from a table that stopped arriving `held` ago, and both
//! are taken here so that every consumer ages it the same way: the neighbours to
//! keep clear of ([`SwarmTable::fixes`]) and the orders to obey
//! ([`SwarmTable::orders`]).

use std::cmp::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::controller::{NeighborFix, SwarmMode};
use crate::fleet::{Directive, GeoPoint, OrdersInForce};
use crate::formation::FormationName;
use crate::precedence::ModePrecedence;
use crate::status::{
    STATUS_ARMED, STATUS_EMERGENCY, STATUS_FULL_VIDEO, STATUS_GPS_OK, STATUS_GUIDED,
};

/// What one node knows about its fleet. The default is what a reader reports for
/// a bus that has published nothing.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SwarmTable {
    /// The fleet this node belongs to.
    pub fleet_id: Option<u16>,
    /// This node's own slot, 0 on a ground station.
    pub slot: Option<u8>,
    /// This node's identity on the bus for this run.
    pub sender_id: Option<String>,
    /// A peer beacons this node's own slot.
    pub slot_conflict: Option<bool>,
    /// The table is authenticated under the fleet's own key. Anything else could
    /// have been forged by whoever is in radio range.
    pub fleet_key_bound: Option<bool>,
    /// The fleet stop as this node holds it.
    pub swarm_stop: Option<SwarmStop>,
    /// The directive in force on this node.
    pub directive: Option<SwarmDirective>,
    /// What this node beacons about itself, `None` on a ground station.
    pub own: Option<SwarmOwn>,
    /// Everybody heard, and the ghosts of airborne aircraft gone silent.
    pub neighbors: Vec<SwarmNeighbor>,
    /// The bus's counters.
    pub counters: SwarmTableCounters,
    /// Every slot registered to the fleet, heard or not.
    pub slots: Vec<SwarmSlot>,
    /// Whether the bus can hear at all.
    pub radio: Option<SwarmRadio>,
}

/// The stop latch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmStop {
    /// The fleet is stopped.
    pub latched: bool,
    /// The highest order epoch held.
    pub epoch: u32,
}

/// The directive in force.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmDirective {
    /// Its epoch.
    pub epoch: u32,
    /// The behaviour.
    pub mode: SwarmMode,
    /// The shape.
    pub formation: FormationName,
    /// The spacing, metres.
    pub spacing_m: f64,
    /// Where the group goes.
    pub goal: Option<GeoPoint>,
    /// The slots it is for.
    pub slots: Vec<u8>,
    /// How long it still holds, milliseconds.
    pub expires_in_ms: u64,
}

/// What a drone's next beacon says about it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SwarmOwn {
    /// Off the ground.
    pub airborne: bool,
    /// Altitude above mean sea level, metres.
    pub alt_msl_m: Option<f64>,
    /// The behaviour it takes part in.
    pub behaviour: SwarmMode,
    /// Its table's hash.
    pub table_hash: Option<u32>,
    /// The return height its autopilot will fly, metres above its home.
    pub return_alt_m: Option<f64>,
    /// The return height its slot gives it, metres above its home.
    pub return_layer_m: Option<f64>,
}

/// One neighbour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmNeighbor {
    /// Its slot.
    pub slot: u8,
    /// Its device, when this node keeps the registry.
    pub device_id: Option<String>,
    /// The sender's uptime, milliseconds, wrapping.
    pub seq_ms: u16,
    /// Latitude, degrees.
    pub lat: Option<f64>,
    /// Longitude, degrees.
    pub lon: Option<f64>,
    /// Altitude above mean sea level, metres.
    pub alt_msl_m: Option<f64>,
    /// Velocity north, metres/second.
    pub vx_ms: Option<f64>,
    /// Velocity east, metres/second.
    pub vy_ms: Option<f64>,
    /// Velocity down, metres/second.
    pub vz_ms: Option<f64>,
    /// Course over ground, degrees.
    pub heading_deg: Option<f64>,
    /// Armed.
    pub armed: bool,
    /// Off the ground.
    pub airborne: bool,
    /// Accepts offboard setpoints.
    pub guided: bool,
    /// Its separation layer has taken over.
    pub emergency: bool,
    /// Its position is a measurement.
    pub gps_ok: bool,
    /// It sends full video.
    pub full_video: bool,
    /// The level actually flying it.
    pub mode_precedence: ModePrecedence,
    /// The behaviour it takes part in.
    pub behaviour: SwarmMode,
    /// Its table's hash.
    pub table_hash: Option<u32>,
    /// It holds the fleet stop.
    pub stop_latched: bool,
    /// The highest order epoch it holds.
    pub stop_epoch: u32,
    /// The return height its autopilot will fly, metres above its own home.
    pub return_alt_m: Option<f64>,
    /// Not heard for [`crate::NEIGHBOR_STALE`]; the row is where it was last.
    pub ghost: bool,
    /// How long ago it was heard, milliseconds.
    pub age_ms: u64,
    /// Signal, dBm.
    pub rssi_dbm: Option<i8>,
    /// Its identity on the bus for its current run.
    pub sender_id: String,
}

/// One registered slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmSlot {
    /// The slot.
    pub slot: u8,
    /// The device it was issued to.
    pub device_id: String,
    /// The last return height heard from it, kept after it goes silent.
    pub return_alt_m: Option<f64>,
}

/// The bus's radio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwarmRadio {
    /// Open.
    pub open: bool,
    /// The interface it is open on.
    pub iface: Option<String>,
}

/// The bus's counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SwarmTableCounters {
    /// Beacons transmitted.
    pub beacons_tx: u64,
    /// Beacons accepted.
    pub beacons_rx: u64,
    /// Frames of another protocol.
    pub beacons_bad_magic: u64,
    /// Frames that did not authenticate.
    pub beacons_bad_tag: u64,
    /// Frames heard before.
    pub beacons_replayed: u64,
    /// Beacons from a second sender on a slot.
    pub beacons_slot_conflict: u64,
    /// Neighbours that went silent.
    pub beacons_stale_dropped: u64,
    /// Neighbours heard now.
    pub neighbors_now: u64,
    /// Ghosts kept clear of.
    pub ghosts_now: u64,
}

impl SwarmTable {
    /// The neighbours with a measured position, `held` after this table arrived,
    /// written into `out`.
    ///
    /// None at all unless the table is authenticated under a bound fleet key:
    /// steering on rows anyone could have forged would hand the aircraft to
    /// whoever is in radio range.
    pub fn fixes(&self, held: Duration, out: &mut Vec<NeighborFix>) {
        out.clear();
        if self.fleet_key_bound != Some(true) {
            return;
        }
        let own = self.sender_id.as_deref().and_then(sender_key);
        out.extend(self.neighbors.iter().filter_map(|n| n.fix(own, held)));
    }

    /// The orders to obey, `held` after this table arrived. A stop holds however
    /// old the table is; a directive only while it has time left, and never past
    /// [`crate::NEIGHBOR_STALE`] of silence from the bus.
    pub fn orders(&self, held: Duration) -> OrdersInForce {
        let stopped = self.swarm_stop.is_some_and(|s| s.latched);
        let live = !stopped && self.fleet_key_bound == Some(true) && held < crate::NEIGHBOR_STALE;
        OrdersInForce {
            stopped,
            directive: self
                .directive
                .as_ref()
                .filter(|d| live && Duration::from_millis(d.expires_in_ms) > held)
                .map(|d| {
                    let order = Directive {
                        mode: d.mode,
                        formation: d.formation,
                        spacing_m: d.spacing_m,
                        goal: d.goal,
                        slots: d.slots.iter().copied().collect(),
                    };
                    (d.epoch, order)
                }),
        }
    }
}

impl SwarmNeighbor {
    /// This neighbour for the control laws, `held` after its table arrived, or
    /// `None` when its position is not a measurement or it is too old to keep.
    fn fix(&self, own_sender: Option<u64>, held: Duration) -> Option<NeighborFix> {
        let (lat_deg, lon_deg, alt_msl_m) = (self.lat?, self.lon?, self.alt_msl_m?);
        if !self.gps_ok || !is_position(lat_deg, lon_deg, alt_msl_m) {
            return None;
        }
        let age = Duration::from_millis(self.age_ms).saturating_add(held);
        if !crate::neighbor::retained(self.airborne, age) {
            return None;
        }
        Some(NeighborFix {
            slot: self.slot,
            lat_deg,
            lon_deg,
            alt_msl_m,
            // The position is known, so an unreported velocity is a hover.
            vn: self.vx_ms.unwrap_or(0.0),
            ve: self.vy_ms.unwrap_or(0.0),
            vd: self.vz_ms.unwrap_or(0.0),
            status: self.status(),
            sender_order: match (own_sender, sender_key(&self.sender_id)) {
                (Some(own), Some(peer)) => own.cmp(&peer),
                _ => Ordering::Equal,
            },
            age,
            airborne: self.airborne,
            behaviour: self.behaviour,
            table_hash: self.table_hash.unwrap_or(0),
        })
    }

    /// The beacon status byte the row was decoded from.
    fn status(&self) -> u8 {
        [
            (self.armed, STATUS_ARMED),
            (self.guided, STATUS_GUIDED),
            (self.emergency, STATUS_EMERGENCY),
            (self.gps_ok, STATUS_GPS_OK),
            (self.full_video, STATUS_FULL_VIDEO),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .fold(self.mode_precedence.as_status_bits(), |s, (_, bit)| s | bit)
    }
}

/// Whether a reported position can be one. A producer that raises its fix bit
/// over the zeroed placeholder is refused here: (0°, 0°) is a real point
/// thousands of kilometres from any site, never an aircraft of this fleet.
fn is_position(lat_deg: f64, lon_deg: f64, alt_msl_m: f64) -> bool {
    alt_msl_m.is_finite()
        && (lat_deg != 0.0 || lon_deg != 0.0)
        && lat_deg.abs() <= 90.0
        && lon_deg.abs() <= 180.0
}

/// A published `sender_id` (16 hex digits, big-endian) as an integer that orders
/// the way its bytes do. Anything else is unknown.
fn sender_key(id: &str) -> Option<u64> {
    (id.len() == 16)
        .then(|| u64::from_str_radix(id, 16).ok())
        .flatten()
}

#[cfg(test)]
mod tests;
