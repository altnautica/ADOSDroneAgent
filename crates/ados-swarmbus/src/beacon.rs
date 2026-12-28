//! The 33-byte swarm beacon: the only message a drone radiates on the swarm bus
//! in steady state.
//!
//! Sized in the range of the shipped cooperative-awareness formats it is
//! descended from (ADS-B 14 B, FLARM about 24 B, ASTM Remote ID 25 B), because
//! the airtime budget at N=24 is the whole reason the swarm fits on one 20 MHz
//! channel (see [`crate::AIRTIME_BUDGET`]). Every field earns its bytes:
//!
//! - **Position and velocity** use the MAVLink `GLOBAL_POSITION_INT` encodings
//!   (degrees x 1e7, cm/s), so filling a beacon from the flight controller's
//!   fused state is a shift, never a lossy re-quantisation.
//! - **Altitude is above mean sea level**, never above home. Every aircraft has a
//!   home of its own; two pads 5 m apart in height would put two aircraft at one
//!   true altitude 5 m apart on paper, which is outside the hard floor.
//! - **Heading is NOT transmitted.** Every reference implementation derives it as
//!   `atan2(v_east, v_north)`; carrying it would cost 2 bytes to restate
//!   information the velocity already holds. [`SwarmBeacon::heading_deg`] is that
//!   derivation.
//! - **`seq_ms`** is the sender's uptime truncated to 16 bits. It is the
//!   dead-reckoning epoch and the staleness signal in one, and it deliberately
//!   does NOT carry wall-clock: two drones with unsynchronised clocks must still
//!   agree on which of two beacons is newer, and a 65.5 s wrap is far longer than
//!   [`ados_swarm::NEIGHBOR_STALE`].
//! - **`status`** packs five independent conditions plus the active mode
//!   precedence into one byte. Each bit is a separate condition, never blended:
//!   an armed drone with a bad GPS fix and an armed drone in emergency are
//!   different situations and the operator surface renders them as different
//!   glyphs.
//! - **`airborne`, `behaviour` and `table_hash`** say whether the sender may be
//!   followed: a parked, returning or disagreeing aircraft is kept clear of and
//!   never steered by.
//! - **`epoch` and `stop_latched`** say which fleet orders the sender holds, so a
//!   node that is behind is sent them again and an operator sees every slot
//!   confirm a stop.
//! - **`return_alt_dm`** is the height its autopilot returns at, so aircraft sent
//!   home together can be checked for crossing at one height.

// The status bit layout is defined once, in the control-law crate, so the bits a
// beacon encodes and the bits a control law reads cannot drift apart.
use ados_swarm::status::{
    STATUS_ARMED, STATUS_EMERGENCY, STATUS_FULL_VIDEO, STATUS_GPS_OK, STATUS_GUIDED,
    STATUS_PRECEDENCE_MASK,
};
use ados_swarm::{FleetState, ModePrecedence, SwarmMode};

/// The beacon's exact on-air length. The wire is written and read field by field
/// by [`SwarmBeacon::encode`]/[`SwarmBeacon::decode`]; the struct is never
/// transmuted.
pub const BEACON_WIRE_LEN: usize = 33;

/// Flag bit 0: off the ground.
const FLAG_AIRBORNE: u8 = 1 << 0;
/// Flag bit 1: the sender holds the fleet stop.
const FLAG_STOP: u8 = 1 << 1;
/// Flag bits 2-3: the behaviour the sender takes part in.
const BEHAVIOUR_SHIFT: u8 = 2;
const BEHAVIOUR_MASK: u8 = 0b11 << BEHAVIOUR_SHIFT;

/// The wire value of a return height the sender does not know.
const RETURN_ALT_UNKNOWN: u16 = u16::MAX;

/// One node's cooperative-awareness broadcast. Little-endian on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SwarmBeacon {
    /// The sender's fleet slot, `1..=ados_link_model::config::FLEET_MAX_SLOTS`. Slot 0
    /// is the ground station, which is not an aircraft and never beacons.
    pub slot: u8,
    /// Sender uptime in milliseconds, truncated to 16 bits. Wraps every 65.536 s.
    pub seq_ms: u16,
    /// Latitude, degrees x 1e7 (`GLOBAL_POSITION_INT.lat`).
    pub lat: i32,
    /// Longitude, degrees x 1e7 (`GLOBAL_POSITION_INT.lon`).
    pub lon: i32,
    /// Altitude above mean sea level, decimetres.
    pub alt_msl_dm: i32,
    /// North velocity, cm/s (NED).
    pub vx_cms: i16,
    /// East velocity, cm/s (NED).
    pub vy_cms: i16,
    /// Down velocity, cm/s (NED). Positive is descending.
    pub vz_cms: i16,
    /// Condition bits plus the mode-precedence field; see the `STATUS_*`
    /// constants.
    pub status: u8,
    /// Off the ground ([`ados_swarm::status::airborne`]).
    pub airborne: bool,
    /// The sender holds the fleet stop.
    pub stop_latched: bool,
    /// The behaviour the sender takes part in, `Hold` for none.
    pub behaviour: SwarmMode,
    /// The hash of the formation table it flies, 0 for none.
    pub table_hash: u32,
    /// The highest fleet-order epoch it holds.
    pub epoch: u32,
    /// The height above its own home its autopilot returns at, decimetres.
    pub return_alt_dm: Option<u16>,
}

impl SwarmBeacon {
    /// Serialize to the exact [`BEACON_WIRE_LEN`] bytes, little-endian.
    pub fn encode(&self) -> [u8; BEACON_WIRE_LEN] {
        let mut flags = self.behaviour.as_code() << BEHAVIOUR_SHIFT;
        if self.airborne {
            flags |= FLAG_AIRBORNE;
        }
        if self.stop_latched {
            flags |= FLAG_STOP;
        }
        let return_alt = self.return_alt_dm.unwrap_or(RETURN_ALT_UNKNOWN);
        let mut out = [0u8; BEACON_WIRE_LEN];
        out[0] = self.slot;
        out[1..3].copy_from_slice(&self.seq_ms.to_le_bytes());
        out[3..7].copy_from_slice(&self.lat.to_le_bytes());
        out[7..11].copy_from_slice(&self.lon.to_le_bytes());
        out[11..15].copy_from_slice(&self.alt_msl_dm.to_le_bytes());
        out[15..17].copy_from_slice(&self.vx_cms.to_le_bytes());
        out[17..19].copy_from_slice(&self.vy_cms.to_le_bytes());
        out[19..21].copy_from_slice(&self.vz_cms.to_le_bytes());
        out[21] = self.status;
        out[22] = flags;
        out[23..27].copy_from_slice(&self.table_hash.to_le_bytes());
        out[27..31].copy_from_slice(&self.epoch.to_le_bytes());
        out[31..33].copy_from_slice(&return_alt.to_le_bytes());
        out
    }

    /// Parse a beacon body. Returns `None` for anything that is not exactly
    /// [`BEACON_WIRE_LEN`] bytes, or names a behaviour that does not exist: the
    /// length is fixed, so a short or long body is a different message and must
    /// never be read as a partially-valid position.
    pub fn decode(buf: &[u8]) -> Option<Self> {
        let buf: &[u8; BEACON_WIRE_LEN] = buf.try_into().ok()?;
        let u16_at = |i: usize| u16::from_le_bytes([buf[i], buf[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
        let flags = buf[22];
        Some(Self {
            slot: buf[0],
            seq_ms: u16_at(1),
            lat: u32_at(3) as i32,
            lon: u32_at(7) as i32,
            alt_msl_dm: u32_at(11) as i32,
            vx_cms: u16_at(15) as i16,
            vy_cms: u16_at(17) as i16,
            vz_cms: u16_at(19) as i16,
            status: buf[21],
            airborne: flags & FLAG_AIRBORNE != 0,
            stop_latched: flags & FLAG_STOP != 0,
            behaviour: SwarmMode::from_code((flags & BEHAVIOUR_MASK) >> BEHAVIOUR_SHIFT)?,
            table_hash: u32_at(23),
            epoch: u32_at(27),
            return_alt_dm: Some(u16_at(31)).filter(|v| *v != RETURN_ALT_UNKNOWN),
        })
    }

    /// This beacon saying which fleet orders its sender holds.
    pub fn with_orders(mut self, orders: &FleetState) -> Self {
        self.epoch = orders.epoch();
        self.stop_latched = orders.stopped();
        self
    }

    /// Latitude in degrees.
    pub fn lat_deg(&self) -> f64 {
        self.lat as f64 / 1e7
    }

    /// Longitude in degrees.
    pub fn lon_deg(&self) -> f64 {
        self.lon as f64 / 1e7
    }

    /// Altitude above mean sea level in metres.
    pub fn alt_msl_m(&self) -> f64 {
        self.alt_msl_dm as f64 / 10.0
    }

    /// The return height above the sender's own home, metres.
    pub fn return_alt_m(&self) -> Option<f64> {
        self.return_alt_dm.map(|dm| f64::from(dm) / 10.0)
    }

    /// North velocity in m/s.
    pub fn vx_ms(&self) -> f64 {
        self.vx_cms as f64 / 100.0
    }

    /// East velocity in m/s.
    pub fn vy_ms(&self) -> f64 {
        self.vy_cms as f64 / 100.0
    }

    /// Down velocity in m/s (positive descending).
    pub fn vz_ms(&self) -> f64 {
        self.vz_cms as f64 / 100.0
    }

    /// Course over ground in degrees clockwise from north, `[0, 360)`, derived
    /// as `atan2(east, north)` rather than transmitted.
    ///
    /// A stationary vehicle has no course, and `atan2(0, 0)` is defined as 0, so
    /// a hovering drone reads 0° (due north) — the same convention every ADS-B
    /// and FLARM consumer applies. A consumer that must distinguish "pointing
    /// north" from "not moving" checks the velocity magnitude, not the heading.
    pub fn heading_deg(&self) -> f64 {
        let deg = self.vy_ms().atan2(self.vx_ms()).to_degrees();
        if deg < 0.0 {
            deg + 360.0
        } else {
            deg
        }
    }

    /// The vehicle reports armed ([`STATUS_ARMED`]).
    pub fn armed(&self) -> bool {
        self.status & STATUS_ARMED != 0
    }

    /// The vehicle accepts offboard setpoints ([`STATUS_GUIDED`]).
    pub fn guided(&self) -> bool {
        self.status & STATUS_GUIDED != 0
    }

    /// The separation layer has taken over ([`STATUS_EMERGENCY`]).
    pub fn emergency(&self) -> bool {
        self.status & STATUS_EMERGENCY != 0
    }

    /// The GPS fix is usable ([`STATUS_GPS_OK`]).
    pub fn gps_ok(&self) -> bool {
        self.status & STATUS_GPS_OK != 0
    }

    /// This drone's video tier is `main`: it sends full video ([`STATUS_FULL_VIDEO`]).
    pub fn full_video(&self) -> bool {
        self.status & STATUS_FULL_VIDEO != 0
    }

    /// The sender's active mode-precedence level, decoded from `status` bits 5-7.
    pub fn precedence(&self) -> ModePrecedence {
        ModePrecedence::from_status_bits(self.status)
    }

    /// Overwrite the mode-precedence field, leaving the five condition bits
    /// untouched. The onboard autonomy layer calls this each control tick with
    /// the level that actually governed the vehicle, not the commanded one.
    pub fn set_precedence(&mut self, level: ModePrecedence) {
        self.status = (self.status & !STATUS_PRECEDENCE_MASK) | level.as_status_bits();
    }
}

#[cfg(test)]
mod tests;
