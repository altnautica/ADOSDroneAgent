//! What a beacon says about this node: battery, mode and position from the
//! MAVLink service's state socket while the flight controller is heard, with
//! this node's own GNSS receiver (the GNSS service's sidecar) standing in for a
//! position the flight controller does not currently have.
//!
//! Only current readings go on the air. The router keeps the last value it
//! decoded for as long as it runs, so a fix is used only while the snapshot
//! states a young `position_age_ms`, and the sidecar only inside its registered
//! freshness window. A beacon without a position is sent rather than an old one.

use std::time::{Duration, SystemTime};

use serde_json::Value;
use tokio::io::BufReader;
use tokio::net::UnixStream;

use ados_protocol::sidecar::Reading;

use crate::frame::Beacon;

const STATE_READ_TIMEOUT: Duration = Duration::from_millis(500);
/// The oldest flight-controller fix a beacon may carry.
const MAX_FIX_AGE_MS: u64 = 5_000;

/// One vehicle-state snapshot (the router pushes the last-known one on
/// connect), or `None` when the socket is absent or silent.
async fn read_state() -> Option<Value> {
    let path = ados_protocol::paths::run_dir().join(ados_protocol::paths::STATE_SOCK);
    let stream = UnixStream::connect(path).await.ok()?;
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    tokio::time::timeout(
        STATE_READ_TIMEOUT,
        ados_protocol::state::read_state_value_into(&mut reader, &mut buf),
    )
    .await
    .ok()?
    .ok()?
}

type Fix = ((f64, f64), Option<f64>);

/// The flight controller's position and altitude, when it is a recent fix.
fn state_fix(state: &Value) -> Option<Fix> {
    let age_ms = state.get("position_age_ms")?.as_u64()?;
    if age_ms > MAX_FIX_AGE_MS {
        return None;
    }
    let pos = state.get("position")?;
    let lat = pos.get("lat")?.as_f64()?;
    let lon = pos.get("lon")?.as_f64()?;
    if lat == 0.0 && lon == 0.0 {
        return None;
    }
    Some(((lat, lon), pos.get("alt_msl").and_then(Value::as_f64)))
}

/// The position and altitude of the sidecar's first receiver with a fix.
fn gnss_fix(gnss: &Value) -> Option<Fix> {
    let rx = gnss.get("receivers")?.as_array()?.iter().find(|r| {
        r.get("fix")
            .and_then(Value::as_str)
            .is_some_and(|f| f != "none")
    })?;
    Some((
        (rx.get("lat_deg")?.as_f64()?, rx.get("lon_deg")?.as_f64()?),
        rx.get("h_msl_m").and_then(Value::as_f64),
    ))
}

/// The beacon for the readings at hand. A node with no position still beacons
/// (its presence and battery are still news), with the position fields empty.
pub fn beacon(state: Option<&Value>, gnss: Option<&Value>, ground_station: bool) -> Beacon {
    // Without a live heartbeat every flight-controller reading is a leftover.
    let state = state.filter(|s| s.get("mavlink_alive") == Some(&Value::Bool(true)));
    let fix = state
        .and_then(state_fix)
        .or_else(|| gnss.and_then(gnss_fix));
    let fallback_mode = if ground_station { "GS" } else { "" };
    Beacon {
        position: fix.map(|f| f.0),
        alt_m: fix.and_then(|f| f.1),
        battery_pct: state
            .and_then(|s| s.pointer("/battery/remaining"))
            .and_then(Value::as_f64)
            .filter(|v| (0.0..=100.0).contains(v))
            .map(|v| v.round() as u8),
        mode: state
            .and_then(|s| s.get("mode"))
            .and_then(Value::as_str)
            .unwrap_or(fallback_mode)
            .to_string(),
    }
}

/// This node's beacon now.
pub async fn current() -> Beacon {
    let state = read_state().await;
    let gnss = match ados_protocol::sidecar::read_fresh::<Value>("gnss", SystemTime::now()) {
        Reading::Fresh(v) => Some(v),
        _ => None,
    };
    let ground_station = ados_config::profile::node_profile() == "ground_station";
    beacon(state.as_ref(), gnss.as_ref(), ground_station)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state(age_ms: Value, alive: bool) -> Value {
        json!({
            "mavlink_alive": alive,
            "mode": "AUTO",
            "position": {"lat": 12.97, "lon": 77.59, "alt_msl": 920.4},
            "position_age_ms": age_ms,
            "battery": {"remaining": 81},
        })
    }

    fn gnss() -> Value {
        json!({"receivers": [{"fix": "3d", "lat_deg": 1.5, "lon_deg": 2.5, "h_msl_m": 10.0}]})
    }

    #[test]
    fn a_live_vehicle_beacons_its_own_fix() {
        let b = beacon(Some(&state(json!(200), true)), Some(&gnss()), false);
        assert_eq!(b.mode, "AUTO");
        assert_eq!(b.battery_pct, Some(81));
        assert_eq!(b.position, Some((12.97, 77.59)));
    }

    #[test]
    fn a_frozen_fix_is_never_radiated() {
        for age in [json!(60_000), Value::Null] {
            let b = beacon(Some(&state(age.clone(), true)), None, false);
            assert_eq!(b.position, None, "{age}");
            assert_eq!(b.alt_m, None);
            // The heartbeat is live, so battery and mode still are.
            assert_eq!(b.battery_pct, Some(81));
            assert_eq!(b.mode, "AUTO");
        }
        // The node's own receiver stands in for the position only.
        let b = beacon(Some(&state(json!(60_000), true)), Some(&gnss()), false);
        assert_eq!(b.position, Some((1.5, 2.5)));
        assert_eq!(b.mode, "AUTO");
    }

    #[test]
    fn a_lost_flight_controller_contributes_nothing() {
        let b = beacon(Some(&state(json!(100), false)), None, false);
        assert_eq!((b.position, b.battery_pct), (None, None));
        assert_eq!(b.mode, "");
    }

    #[test]
    fn only_a_ground_station_is_labelled_as_one() {
        let b = beacon(None, Some(&gnss()), true);
        assert_eq!(b.mode, "GS");
        assert_eq!(b.alt_m, Some(10.0));
        assert_eq!(beacon(None, Some(&gnss()), false).mode, "");
        let none = json!({"receivers": [{"fix": "none"}]});
        assert_eq!(beacon(None, Some(&none), true).position, None);
    }
}
