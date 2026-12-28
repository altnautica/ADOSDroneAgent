//! What this layer tells the rest of the agent, and what it reads out of the
//! autopilot's parameters.
//!
//! The neighbour table comes in as [`ados_swarm::SwarmTable`], the record the
//! swarm bus publishes. What the layer is doing goes out in this router's own
//! state snapshot under the keys here, and `ados_swarmbus::vehicle` folds it into
//! the beacon exactly as it does the full-video bit.

/// State-snapshot key carrying this node's active precedence level, as
/// `ModePrecedence::as_wire`. Absent reads as `hold`.
#[cfg(any(unix, test))]
pub const EXTRA_PRECEDENCE: &str = "swarm_precedence";

/// State-snapshot key carrying this node's emergency condition (beacon status bit
/// 2). Absent reads as false.
#[cfg(any(unix, test))]
pub const EXTRA_EMERGENCY: &str = "swarm_emergency";

/// State-snapshot key carrying what this node takes part in and how high it
/// returns: `behaviour`, `table_hash`, `return_alt_m` (the autopilot's own return
/// height) and `return_layer_m` (the one its slot gives it), heights above home.
#[cfg(any(unix, test))]
pub const EXTRA_SWARM: &str = "swarm";

/// The hardest the vehicle brakes when its autopilot follows a velocity setpoint,
/// m/s², or `None` when no parameter says.
pub fn brake_mps2(param: impl Fn(&str) -> Option<f64>) -> Option<f64> {
    first_positive(
        param,
        &[("WP_ACC", 1.0), ("WPNAV_ACCEL", 0.01), ("MPC_ACC_HOR", 1.0)],
    )
}

/// The height above home the autopilot returns at, metres, or `None` when no
/// parameter says or it returns at whatever height it has.
#[cfg(any(unix, test))]
pub fn return_alt_m(param: impl Fn(&str) -> Option<f64>) -> Option<f64> {
    first_positive(
        param,
        &[
            ("RTL_ALT_M", 1.0),
            ("RTL_ALT", 0.01),
            ("RTL_ALTITUDE", 1.0),
            ("ALT_HOLD_RTL", 0.01),
            ("RTL_RETURN_ALT", 1.0),
        ],
    )
}

/// The first of `names` that holds a positive value, times its scale.
fn first_positive(param: impl Fn(&str) -> Option<f64>, names: &[(&str, f64)]) -> Option<f64> {
    names
        .iter()
        .find_map(|(name, scale)| param(name).map(|v| v * scale))
        .filter(|v| v.is_finite() && *v > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Set = &'static [(&'static str, f64)];

    /// One aircraft's parameters.
    fn params(set: Set) -> impl Fn(&str) -> Option<f64> {
        move |name| set.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
    }

    #[test]
    fn braking_and_return_height_read_in_the_unit_each_firmware_uses() {
        let cases: [(Set, Option<f64>, Option<f64>); 6] = [
            (
                &[("WP_ACC", 2.5), ("RTL_ALT_M", 30.0)],
                Some(2.5),
                Some(30.0),
            ),
            (
                &[("WPNAV_ACCEL", 250.0), ("RTL_ALT", 1500.0)],
                Some(2.5),
                Some(15.0),
            ),
            (
                &[("MPC_ACC_HOR", 3.0), ("RTL_RETURN_ALT", 60.0)],
                Some(3.0),
                Some(60.0),
            ),
            (&[("RTL_ALTITUDE", 100.0)], None, Some(100.0)),
            (&[("ALT_HOLD_RTL", 10_000.0)], None, Some(100.0)),
            // Nothing cached yet.
            (&[], None, None),
        ];
        for (set, brake, height) in cases {
            assert_eq!(brake_mps2(params(set)), brake, "{set:?}");
            assert_eq!(return_alt_m(params(set)), height, "{set:?}");
        }
    }

    /// An autopilot told to return at its current height names no height.
    #[test]
    fn a_return_at_the_current_height_is_no_height() {
        for set in [&[("RTL_ALT", 0.0)], &[("RTL_ALTITUDE", -1.0)]] {
            assert_eq!(return_alt_m(params(set)), None, "{set:?}");
        }
    }
}
