//! Filling this node's own beacon from the flight controller's fused state.
//!
//! The MAVLink router owns vehicle state and publishes a snapshot on
//! `/run/ados/state.sock` at ~10 Hz; this reads that snapshot rather than opening a
//! second path to the flight controller. [`beacon_from_state`] is the whole
//! conversion, kept pure so the field mapping is testable without a socket.
//!
//! Every field the beacon carries already exists in the snapshot in the encoding
//! the beacon wants, because both are MAVLink `GLOBAL_POSITION_INT` derivatives —
//! so this is a scale, never a re-derivation.

use ados_link_model::encoder::VideoTier;
use serde::Deserialize;
use serde_json::Value;

use crate::beacon::SwarmBeacon;
use ados_swarm::status::{
    STATUS_ARMED, STATUS_EMERGENCY, STATUS_FULL_VIDEO, STATUS_GPS_OK, STATUS_GUIDED,
};
use ados_swarm::table::SwarmOwn;
use ados_swarm::{ModePrecedence, SwarmMode};

/// The lowest `GPS_RAW_INT.fix_type` that counts as a usable fix
/// (`GPS_FIX_TYPE_3D_FIX`).
///
/// A 2D fix has no altitude, and the separation layer works in three dimensions:
/// a neighbour whose altitude is a guess must not be separated against as though
/// it were measured. Below this the [`STATUS_GPS_OK`] bit stays clear and the
/// position is broadcast anyway, flagged — every consumer can then decide, rather
/// than the position simply vanishing from the fleet view.
pub const MIN_USABLE_FIX_TYPE: i64 = 3;

/// Read a nested `f64` out of the state snapshot, e.g. `("position", "lat")`.
fn nested_f64(state: &Value, group: &str, field: &str) -> Option<f64> {
    state.get(group)?.get(field)?.as_f64()
}

/// Saturating conversion of a scaled float to the beacon's integer field.
///
/// Saturating rather than wrapping: a garbage or infinite reading must clamp to
/// the representable extreme, never wrap a northbound velocity into a southbound
/// one. `as` on a float in Rust already saturates and maps NaN to 0, which is the
/// behaviour wanted; this names it so the intent is not mistaken for an accident.
fn saturating_i32(v: f64) -> i32 {
    v as i32
}

/// Same for the 16-bit fields.
fn saturating_i16(v: f64) -> i16 {
    v as i16
}

/// Whether the flight controller says it is on the ground, `None` when it says
/// nothing usable.
fn landed(state: &Value) -> Option<bool> {
    match state.get("landed_state")?.as_str()? {
        "on_ground" => Some(true),
        "in_air" | "takeoff" | "landing" => Some(false),
        _ => None,
    }
}

/// Build this node's beacon from a state snapshot.
///
/// `slot` and `seq_ms` come from the caller (the config and the service's own
/// uptime); everything else comes from the snapshot. An absent or non-object
/// snapshot yields a beacon carrying only the slot and sequence, with a zeroed
/// position and every condition bit clear — which reads, correctly, as "this node
/// is on the bus but has no fix and is not armed".
///
/// `position_trusted` says whether the snapshot's position fix is fresh enough to
/// radiate. When it is not, the position, altitude and velocity go out as zero
/// and [`STATUS_GPS_OK`] stays clear, because every receiver dead-reckons those
/// fields forward and a frozen fix would read as a node still flying on a track
/// it has left. Every other bit still comes from the snapshot: a drone that loses
/// GPS mid-flight is still armed, still in its mode, still sending full video, and still
/// under whatever precedence governs it, and the fleet must keep reading that.
///
/// `full_video` means the drone's video tier is `main`: it sends full video. It is read
/// from the snapshot's `video_tier` extra, which the video service publishes. An
/// absent or null tier leaves it clear: a drone whose video service says nothing
/// must not claim the full-video allocation.
///
/// Four readings are agent-maintained rather than vehicle-sourced, and all four
/// arrive as snapshot extras because their producers run in other processes:
/// `video_tier` from the video service (above), and `swarm_precedence`,
/// `swarm_emergency` and `swarm` (the behaviour, its table's hash and the return
/// height) from the MAVLink router, which runs the onboard autonomy layer over the
/// FC link it owns. Each has a safe absent reading — not `main`, `hold`,
/// not-in-override, taking part in nothing — so a node running none of those layers
/// radiates an honest beacon rather than a defaulted-to-plausible one.
pub fn beacon_from_state(
    state: Option<&Value>,
    position_trusted: bool,
    slot: u8,
    seq_ms: u16,
) -> SwarmBeacon {
    let mut b = SwarmBeacon {
        slot,
        seq_ms,
        ..SwarmBeacon::default()
    };
    let Some(state) = state else {
        return b;
    };

    let mut status = 0u8;
    if position_trusted {
        b.lat = nested_f64(state, "position", "lat")
            .map(|v| saturating_i32(v * 1e7))
            .unwrap_or(0);
        b.lon = nested_f64(state, "position", "lon")
            .map(|v| saturating_i32(v * 1e7))
            .unwrap_or(0);
        // Above mean sea level: a height above home means something else on every
        // aircraft of the fleet.
        b.alt_msl_dm = nested_f64(state, "position", "alt_msl")
            .map(|v| saturating_i32(v * 10.0))
            .unwrap_or(0);
        b.vx_cms = nested_f64(state, "velocity", "vx")
            .map(|v| saturating_i16(v * 100.0))
            .unwrap_or(0);
        b.vy_cms = nested_f64(state, "velocity", "vy")
            .map(|v| saturating_i16(v * 100.0))
            .unwrap_or(0);
        b.vz_cms = nested_f64(state, "velocity", "vz")
            .map(|v| saturating_i16(v * 100.0))
            .unwrap_or(0);
        if state
            .get("gps")
            .and_then(|g| g.get("fix_type"))
            .and_then(Value::as_i64)
            .unwrap_or(0)
            >= MIN_USABLE_FIX_TYPE
        {
            status |= STATUS_GPS_OK;
        }
    }

    let armed = state.get("armed").and_then(Value::as_bool).unwrap_or(false);
    if armed {
        status |= STATUS_ARMED;
    }
    // Read even over an untrusted fix: an aircraft that loses GPS has not landed.
    b.airborne = ados_swarm::status::airborne(
        armed,
        landed(state),
        nested_f64(state, "position", "alt_rel").unwrap_or(0.0),
    );
    if let Some(swarm) = state.get("swarm") {
        b.behaviour = swarm
            .get("behaviour")
            .and_then(|v| SwarmMode::deserialize(v).ok())
            .unwrap_or_default();
        b.table_hash = swarm
            .get("table_hash")
            .and_then(Value::as_u64)
            .and_then(|h| u32::try_from(h).ok())
            .unwrap_or(0);
        b.return_alt_dm = swarm
            .get("return_alt_m")
            .and_then(Value::as_f64)
            .filter(|m| *m > 0.0)
            .map(|m| (m * 10.0).min(f64::from(u16::MAX - 1)) as u16);
    }
    // The bus advertises whether this vehicle is in a mode that accepts the
    // offboard setpoints the autonomy layer sends. Which mode that is depends on
    // the firmware -- ArduPilot's GUIDED and PX4's OFFBOARD mean the same thing
    // here -- so matching only the name "guided" made every PX4 neighbour render
    // as un-commandable to the whole fleet regardless of what it was actually
    // doing. Upper-cased first because the wire value is the flight
    // controller's own mode string and the shared predicate matches the decoded
    // spelling.
    if state
        .get("mode")
        .and_then(Value::as_str)
        .is_some_and(|m| ados_protocol::accepts_offboard_setpoints(&m.to_ascii_uppercase()))
    {
        status |= STATUS_GUIDED;
    }
    if state
        .get("video_tier")
        .and_then(Value::as_str)
        .is_some_and(|t| t == VideoTier::Main.as_str())
    {
        status |= STATUS_FULL_VIDEO;
    }
    // The emergency bit and the precedence field come from the onboard autonomy
    // layer, which runs in the MAVLink router (it owns the FC link the control loop
    // commands through). It publishes both into this snapshot as `swarm_precedence`
    // and `swarm_emergency`, so the two processes meet in exactly one place — the
    // same seam `video_tier` uses for the full-video bit.
    //
    // An absent key reads as `hold` / not-in-override, which is the
    // steady state: a node with no autonomy layer running radiates zeroes in the
    // precedence field and no emergency bit, and every reader honestly decodes it as
    // "this drone is not being flown by the swarm layer".
    if state
        .get("swarm_emergency")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        status |= STATUS_EMERGENCY;
    }
    b.status = status;
    b.set_precedence(
        state
            .get("swarm_precedence")
            .and_then(Value::as_str)
            .map(ModePrecedence::from_wire)
            .unwrap_or_default(),
    );
    b
}

/// What `beacon` says about this node, for its own table, with the return height
/// `state` says its slot gives it.
pub fn own_status(beacon: &SwarmBeacon, state: Option<&Value>) -> SwarmOwn {
    SwarmOwn {
        airborne: beacon.airborne,
        alt_msl_m: beacon.gps_ok().then(|| beacon.alt_msl_m()),
        behaviour: beacon.behaviour,
        table_hash: Some(beacon.table_hash).filter(|h| *h != 0),
        return_alt_m: beacon.return_alt_m(),
        return_layer_m: state.and_then(|s| s.get("swarm")?.get("return_layer_m")?.as_f64()),
    }
}

#[cfg(test)]
mod tests;
