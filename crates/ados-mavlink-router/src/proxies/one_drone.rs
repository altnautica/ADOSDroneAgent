//! A WebSocket client that wants one drone.
//!
//! A ground station republishes every drone of its fleet on one fan-out. A
//! client that opens a session per drone would be sent the whole fleet on each
//! of them, so it names the drone on the URL by its device id
//! ([`MAVLINK_WS_DEVICE_PARAM`]). It is then sent what came over that drone's own
//! links, and what it sends is for that drone alone
//! ([`crate::fleet_lan::FleetLan::route`]). The MAVLink system id plays no part:
//! two drones may use the same one. A client that names none is sent everything.

use ados_protocol::aux_mux::DroneAddress;
use ados_protocol::ws_ticket::{percent_decode_once, MAVLINK_WS_DEVICE_PARAM};
use tokio_tungstenite::tungstenite::http::StatusCode;

use crate::fleet_lan::FleetLan;

/// What this parameter was before drones were named by device id. A client that
/// still sends it would take the merged stream for one drone's.
const SYSTEM_PARAM: &str = "system";

/// Why a handshake is refused: the status and what to tell the client.
pub(super) type Refused = (StatusCode, &'static str);

/// The drone a handshake's query string asks for: `Ok(None)` when it asks for
/// none, or for this drone itself, whose whole stream is its own.
pub(super) fn requested(
    query: Option<&str>,
    fleet: Option<&FleetLan>,
    own_device_id: &str,
) -> Result<Option<DroneAddress>, Refused> {
    let mut asked: Option<String> = None;
    for pair in query.unwrap_or_default().split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let bad = match name {
            MAVLINK_WS_DEVICE_PARAM => match percent_decode_once(value) {
                Some(id) if !id.is_empty() => asked.replace(id).is_some(),
                _ => true,
            },
            SYSTEM_PARAM => true,
            _ => false,
        };
        if bad {
            return Err((
                StatusCode::BAD_REQUEST,
                "Name one drone by its device id: ?device=<id>.",
            ));
        }
    }
    let Some(device_id) = asked else {
        return Ok(None);
    };
    let unknown = (StatusCode::NOT_FOUND, "No drone here has this device id.");
    match fleet {
        Some(fleet) => fleet.address_of(&device_id).map(Some).ok_or(unknown),
        None if device_id == own_device_id => Ok(None),
        None => Err(unknown),
    }
}

#[cfg(test)]
mod tests;
