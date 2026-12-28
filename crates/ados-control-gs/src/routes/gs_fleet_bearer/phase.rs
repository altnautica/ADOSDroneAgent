//! Whether a drone may be moved to another link for the sake of the airtime.
//!
//! Losing a link for a moment matters most while a drone takes off, lands or
//! flies home, so the balance of the airtime waits for it to be done. A phase
//! that is not known counts as one of those.

use serde_json::Value;

/// What a drone is doing, as far as moving it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Disarmed.
    Ground,
    /// In the air, in a mode that neither leaves nor seeks the ground.
    Steady,
    /// Armed on the ground, or climbing out.
    Takeoff,
    Landing,
    Returning,
}

/// Modes that fly home, by the names the state snapshot gives them.
const RETURN_MODES: [&str; 5] = ["RTL", "SMART_RTL", "AUTO_RTL", "QRTL", "AUTO.RTL"];
const LANDING_MODES: [&str; 7] = [
    "LAND",
    "QLAND",
    "LOITER_ALT_QLAND",
    "AUTOROTATE",
    "AUTO.LAND",
    "AUTO.PRECLAND",
    "AUTO.RTGS",
];
/// Modes in which the companion computer flies the drone, also home: the mode
/// does not say where to.
const COMPANION_MODES: [&str; 3] = ["GUIDED", "GUIDED_NOGPS", "OFFBOARD"];

impl Phase {
    /// The phase in a vehicle's telemetry, the drone's own answer or its row in
    /// the router's snapshot; `None` while it cannot be told.
    pub fn read(vehicle: &Value) -> Option<Self> {
        let text = |key: &str| vehicle.get(key).and_then(Value::as_str);
        if !vehicle.get("armed")?.as_bool()? {
            return Some(Self::Ground);
        }
        let mode = text("mode").filter(|m| !m.is_empty() && !m.starts_with("MODE_"))?;
        if RETURN_MODES.contains(&mode) {
            return Some(Self::Returning);
        }
        if LANDING_MODES.contains(&mode) {
            return Some(Self::Landing);
        }
        match text("landed_state")? {
            "on_ground" | "takeoff" => Some(Self::Takeoff),
            "landing" => Some(Self::Landing),
            "in_air" if mode == "AUTO.TAKEOFF" => Some(Self::Takeoff),
            "in_air" if !COMPANION_MODES.contains(&mode) => Some(Self::Steady),
            _ => None,
        }
    }

    /// Whether the balance of the airtime may move the drone now.
    pub fn may_move(phase: Option<Self>) -> bool {
        matches!(phase, Some(Self::Ground | Self::Steady))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_drone_on_the_ground_or_in_steady_flight_may_move() {
        let vehicle = |armed: Value, mode: &str, landed: Value| {
            Phase::read(&json!({"armed": armed, "mode": mode, "landed_state": landed}))
        };
        let on = || json!(true);
        for (phase, want) in [
            (
                vehicle(json!(false), "RTL", json!(null)),
                Some(Phase::Ground),
            ),
            (
                vehicle(on(), "LOITER", json!("in_air")),
                Some(Phase::Steady),
            ),
            (vehicle(on(), "AUTO", json!("in_air")), Some(Phase::Steady)),
            (
                vehicle(on(), "LOITER", json!("on_ground")),
                Some(Phase::Takeoff),
            ),
            (
                vehicle(on(), "AUTO", json!("takeoff")),
                Some(Phase::Takeoff),
            ),
            (
                vehicle(on(), "AUTO.TAKEOFF", json!("in_air")),
                Some(Phase::Takeoff),
            ),
            (
                vehicle(on(), "AUTO", json!("landing")),
                Some(Phase::Landing),
            ),
            (
                vehicle(on(), "QLAND", json!("in_air")),
                Some(Phase::Landing),
            ),
            (
                vehicle(on(), "SMART_RTL", json!("in_air")),
                Some(Phase::Returning),
            ),
            (
                vehicle(on(), "AUTO.RTL", json!(null)),
                Some(Phase::Returning),
            ),
            // The companion may be flying it home; the mode does not say.
            (vehicle(on(), "GUIDED", json!("in_air")), None),
            (vehicle(on(), "LOITER", json!(null)), None),
            (vehicle(on(), "LOITER", json!("undefined")), None),
            (vehicle(on(), "MODE_77", json!("in_air")), None),
            (vehicle(json!(null), "LOITER", json!("in_air")), None),
        ] {
            assert_eq!(phase, want);
            let may = matches!(want, Some(Phase::Ground | Phase::Steady));
            assert_eq!(Phase::may_move(phase), may, "{want:?}");
        }
    }
}
