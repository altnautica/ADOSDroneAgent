//! MAVLink v2 signing capability + state read routes.
//!
//! The agent never holds a signing key. These read routes let the GCS detect
//! whether the connected FC supports MAVLink v2 signing and read the
//! observational signed-frame counters. Capability reads the vehicle-state
//! snapshot the MAVLink service publishes on `/run/ados/state.sock` (held by the
//! [`StateIpcClient`](crate::ipc)):
//!
//! - **`/api/mavlink/signing/capability`** runs the capability check over the FC
//!   connection flag and the autopilot id from the snapshot. ArduPilot keeps the
//!   signing key in its own persistent store, written with `SETUP_SIGNING`, and
//!   exposes no `SIGNING_*` parameter, so support is decided by the autopilot
//!   family, not by the param tree. Any other firmware reports unsupported with a
//!   specific reason enum.
//! - **`/api/mavlink/signing/counters`** reports signed-frame counters. The agent
//!   validates nothing (it holds no key); the counters would only confirm signed
//!   frames are transiting. No process on the node observes frames for signing
//!   today, so nothing is measured and the route says so: `observed: false` with
//!   every count `null`. A zero would read as "measured, and no signed frame was
//!   seen", which is a different and usually false claim.
//!
//! There is no signing-enforcement flag to read or set: ArduPilot has no
//! `SIGNING_*` parameter. Once its store holds a key it rejects unsigned traffic
//! on every link but channel 0 (normally USB), and it reports nothing about it.
//!
//! The agent never signs, so once the FC holds a key, the agent's own frames
//! (stream-rate requests, the parameter sweep, swarm setpoints) are dropped on
//! any link but channel 0. Capability carries the MAVLink service's
//! `agent_commands_unsigned_rejected_risk` observation for that case: `true`
//! when the FC answers signed on a serial link other than its USB port,
//! `false` when it does not, `null` when there is no serial link to judge.
//!
//! With no agent running (an empty snapshot), capability reports
//! `fc_not_connected` and counters report unmeasured, each a valid,
//! GCS-parseable body rather than a failure.

use axum::extract::State;
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use ados_control_core::state::AppState;

/// MAV_AUTOPILOT enum values the capability check distinguishes. ArduPilot is the
/// only firmware that gets the persistent signing store the GCS targets; PX4 and
/// the heartbeat-only / non-MAVLink case each get a specific reason (the
/// `MAV_AUTOPILOT_*` enum values).
const MAV_AUTOPILOT_ARDUPILOTMEGA: i64 = 3;
const MAV_AUTOPILOT_INVALID: i64 = 8;
const MAV_AUTOPILOT_PX4: i64 = 12;

/// Why signing is or is not supported on the connected FC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SigningReason {
    Ok,
    FcNotConnected,
    FirmwareNotSupported,
    FirmwarePx4NoPersistentStore,
    MspProtocol,
}

/// `GET /api/mavlink/signing/capability`: whether the connected FC supports
/// MAVLink v2 signing.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SigningCapability {
    pub supported: bool,
    pub reason: SigningReason,
    /// The autopilot's display name; null before the first heartbeat.
    pub firmware_name: Option<String>,
    /// Always null: the GCS fills it from AUTOPILOT_VERSION.
    pub firmware_version: Option<String>,
    /// Whether the cached param tree carries any `SIGNING_*` name
    /// (information only; it does not gate support).
    pub signing_params_present: bool,
    /// Whether the FC will drop the agent's unsigned frames; null when there
    /// is no serial link to judge.
    pub agent_commands_unsigned_rejected_risk: Option<bool>,
}

/// `GET /api/mavlink/signing/counters`: the observational signed-frame
/// counters. Nothing observes signed frames on the node, so `observed` is
/// false and every count is null.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SigningCounters {
    pub observed: bool,
    pub tx_signed_count: Option<u64>,
    pub rx_signed_count: Option<u64>,
    pub last_signed_rx_at: Option<f64>,
}

/// `GET /api/mavlink/signing/capability` → whether the connected FC supports
/// MAVLink v2 signing.
///
/// Reads the FC connection flag and the autopilot id from the live state snapshot
/// and runs the capability check. Returns
/// `{supported, reason, firmware_name, firmware_version, signing_params_present,
/// agent_commands_unsigned_rejected_risk}`.
/// `signing_params_present` is informational only (whether the cached param tree
/// carries any `SIGNING_*` name); it does not gate support. The `reason` enum:
/// `ok | fc_not_connected | firmware_not_supported |
/// firmware_px4_no_persistent_store | msp_protocol`. An absent snapshot reads as
/// disconnected → `fc_not_connected`. Guaranteed-200, never 500.
pub async fn capability(State(state): State<AppState>) -> Json<SigningCapability> {
    let snapshot = state.state.snapshot();
    let connected = fc_connected_from_snapshot(snapshot.as_ref());
    let autopilot = autopilot_from_snapshot(snapshot.as_ref());
    // `signing_params_present` is informational; an unreadable cache reads as
    // "no SIGNING_* names seen", which never changes `supported`.
    let params =
        ados_control_core::param_store::read_param_blob(&state.params_path).unwrap_or_default();
    Json(detect_capability(
        connected,
        autopilot,
        signing_params_present(&params),
        unsigned_risk_from_snapshot(snapshot.as_ref()),
    ))
}

/// The MAVLink service's unsigned-command risk observation from a snapshot:
/// a bool when measured, `None` when absent or unmeasured.
fn unsigned_risk_from_snapshot(snapshot: Option<&Value>) -> Option<bool> {
    snapshot
        .and_then(Value::as_object)
        .and_then(|m| m.get("agent_commands_unsigned_rejected_risk"))
        .and_then(Value::as_bool)
}

/// `GET /api/mavlink/signing/counters` → the observational signed-frame counters.
///
/// The agent holds no signing key and validates nothing. No process on the node
/// observes frames for signing, so nothing is measured: `{observed: false,
/// tx_signed_count: null, rx_signed_count: null, last_signed_rx_at: null}`.
pub async fn counters() -> Json<SigningCounters> {
    Json(SigningCounters {
        observed: false,
        tx_signed_count: None,
        rx_signed_count: None,
        last_signed_rx_at: None,
    })
}

/// Read the FC connection flag out of a snapshot. Absent snapshot or absent flag
/// reads as disconnected.
fn fc_connected_from_snapshot(snapshot: Option<&Value>) -> bool {
    snapshot
        .and_then(Value::as_object)
        .and_then(|m| m.get("fc_connected"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Read the MAV_AUTOPILOT id out of a snapshot's `autopilot` field. Absent or
/// non-numeric reads as `0`. A JSON `0`, a `null`, and an absent key all
/// collapse to `0`.
fn autopilot_from_snapshot(snapshot: Option<&Value>) -> i64 {
    snapshot
        .and_then(Value::as_object)
        .and_then(|m| m.get("autopilot"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

/// Whether any `SIGNING_*` param is present in the cached param map. Reported as
/// information only: ArduPilot's signing store is not a parameter, so a real
/// ArduPilot FC normally reports `false` here and is still supported.
fn signing_params_present(params: &serde_json::Map<String, Value>) -> bool {
    params.keys().any(|name| name.starts_with("SIGNING_"))
}

/// The capability check. The FC must be connected and the autopilot must be
/// ArduPilot, whose `SETUP_SIGNING` store is persistent. PX4, the MSP path and any
/// other autopilot report unsupported with a specific reason enum.
fn detect_capability(
    connected: bool,
    autopilot: i64,
    signing_params_present: bool,
    unsigned_risk: Option<bool>,
) -> SigningCapability {
    let answer = |supported, reason, firmware_name, signing_params_present| SigningCapability {
        supported,
        reason,
        firmware_name,
        // The GCS populates firmware_version when it reads AUTOPILOT_VERSION.
        firmware_version: None,
        signing_params_present,
        agent_commands_unsigned_rejected_risk: unsigned_risk,
    };
    if !connected {
        return answer(false, SigningReason::FcNotConnected, None, false);
    }

    let firmware_name = autopilot_name(autopilot);

    if autopilot != MAV_AUTOPILOT_ARDUPILOTMEGA {
        // An autopilot that isn't ArduPilot: PX4 has no persistent signing store,
        // the heartbeat-only / non-MAVLink case is the MSP path, anything else is
        // simply unsupported. (autopilot == 0 here means no heartbeat yet, which
        // is already covered above by the fc_not_connected branch.)
        let reason = if autopilot == MAV_AUTOPILOT_PX4 {
            SigningReason::FirmwarePx4NoPersistentStore
        } else if autopilot == MAV_AUTOPILOT_INVALID {
            SigningReason::MspProtocol
        } else {
            SigningReason::FirmwareNotSupported
        };
        return answer(false, reason, firmware_name, signing_params_present);
    }

    answer(
        true,
        SigningReason::Ok,
        firmware_name,
        signing_params_present,
    )
}

/// The display name for a MAV_AUTOPILOT id.
/// `0` → `None` (no heartbeat received yet); ArduPilot / PX4 / the heartbeat-only
/// case get their names; any other id gets the `Autopilot-<id>` form.
fn autopilot_name(autopilot: i64) -> Option<String> {
    match autopilot {
        0 => None,
        MAV_AUTOPILOT_ARDUPILOTMEGA => Some("ArduPilot".to_string()),
        MAV_AUTOPILOT_PX4 => Some("PX4".to_string()),
        MAV_AUTOPILOT_INVALID => Some("Unknown (non-MAVLink or heartbeat-only)".to_string()),
        other => Some(format!("Autopilot-{other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The capability body as JSON, with no risk observation.
    fn capability_json(connected: bool, autopilot: i64, params: bool) -> Value {
        serde_json::to_value(detect_capability(connected, autopilot, params, None)).unwrap()
    }

    // ── capability: the golden parity fixtures ───────────────────────────────

    #[test]
    fn capability_disconnected_is_the_fc_not_connected_default() {
        // The exact JSON for the disconnected case (no snapshot).
        let got = capability_json(false, 0, false);
        assert_eq!(
            got,
            json!({
                "supported": false,
                "reason": "fc_not_connected",
                "firmware_name": Value::Null,
                "firmware_version": Value::Null,
                "signing_params_present": false,
                "agent_commands_unsigned_rejected_risk": Value::Null,
            })
        );
    }

    #[test]
    fn capability_ardupilot_is_supported_without_signing_params() {
        // A real ArduPilot FC carries no SIGNING_* param: its key store is written
        // with SETUP_SIGNING. Support must not hinge on the param tree.
        let got = capability_json(true, MAV_AUTOPILOT_ARDUPILOTMEGA, false);
        assert_eq!(
            got,
            json!({
                "supported": true,
                "reason": "ok",
                "firmware_name": "ArduPilot",
                "firmware_version": Value::Null,
                "signing_params_present": false,
                "agent_commands_unsigned_rejected_risk": Value::Null,
            })
        );
    }

    #[test]
    fn capability_ardupilot_reports_signing_params_as_information() {
        let got = capability_json(true, MAV_AUTOPILOT_ARDUPILOTMEGA, true);
        assert_eq!(got["supported"], json!(true));
        assert_eq!(got["signing_params_present"], json!(true));
    }

    #[test]
    fn capability_px4_has_no_persistent_store() {
        let got = capability_json(true, MAV_AUTOPILOT_PX4, true);
        assert_eq!(
            got,
            json!({
                "supported": false,
                "reason": "firmware_px4_no_persistent_store",
                "firmware_name": "PX4",
                "firmware_version": Value::Null,
                "signing_params_present": true,
                "agent_commands_unsigned_rejected_risk": Value::Null,
            })
        );
    }

    #[test]
    fn capability_invalid_autopilot_is_the_msp_path() {
        let got = capability_json(true, MAV_AUTOPILOT_INVALID, false);
        assert_eq!(
            got,
            json!({
                "supported": false,
                "reason": "msp_protocol",
                "firmware_name": "Unknown (non-MAVLink or heartbeat-only)",
                "firmware_version": Value::Null,
                "signing_params_present": false,
                "agent_commands_unsigned_rejected_risk": Value::Null,
            })
        );
    }

    #[test]
    fn capability_other_autopilot_is_unsupported_with_a_generic_name() {
        let got = capability_json(true, 99, false);
        assert_eq!(
            got,
            json!({
                "supported": false,
                "reason": "firmware_not_supported",
                "firmware_name": "Autopilot-99",
                "firmware_version": Value::Null,
                "signing_params_present": false,
                "agent_commands_unsigned_rejected_risk": Value::Null,
            })
        );
    }

    // ── snapshot field extraction ────────────────────────────────────────────

    #[test]
    fn fc_connected_reads_the_snapshot_flag() {
        let snap = json!({ "fc_connected": true });
        assert!(fc_connected_from_snapshot(Some(&snap)));
        let snap = json!({ "fc_connected": false });
        assert!(!fc_connected_from_snapshot(Some(&snap)));
        // Absent snapshot / absent flag both read as disconnected.
        assert!(!fc_connected_from_snapshot(None));
        assert!(!fc_connected_from_snapshot(Some(&json!({}))));
    }

    #[test]
    fn autopilot_reads_the_snapshot_id_and_defaults_to_zero() {
        let snap = json!({ "autopilot": 3 });
        assert_eq!(autopilot_from_snapshot(Some(&snap)), 3);
        // Absent snapshot / absent key / a null value all default to 0.
        assert_eq!(autopilot_from_snapshot(None), 0);
        assert_eq!(autopilot_from_snapshot(Some(&json!({}))), 0);
        assert_eq!(
            autopilot_from_snapshot(Some(&json!({"autopilot": null}))),
            0
        );
    }

    #[test]
    fn the_unsigned_command_risk_is_read_from_the_snapshot() {
        let snap = json!({ "agent_commands_unsigned_rejected_risk": true });
        assert_eq!(unsigned_risk_from_snapshot(Some(&snap)), Some(true));
        let snap = json!({ "agent_commands_unsigned_rejected_risk": false });
        assert_eq!(unsigned_risk_from_snapshot(Some(&snap)), Some(false));
        // Unmeasured (null), absent, or no snapshot at all read as null.
        let snap = json!({ "agent_commands_unsigned_rejected_risk": null });
        assert_eq!(unsigned_risk_from_snapshot(Some(&snap)), None);
        assert_eq!(unsigned_risk_from_snapshot(Some(&json!({}))), None);
        assert_eq!(unsigned_risk_from_snapshot(None), None);
        // The observation reaches the body as is.
        let body = serde_json::to_value(detect_capability(true, 3, false, Some(true))).unwrap();
        assert_eq!(body["agent_commands_unsigned_rejected_risk"], json!(true));
    }

    /// A `{name: value}` param map, the shape `crate::param_store` projects.
    fn param_map(body: Value) -> serde_json::Map<String, Value> {
        body.as_object().cloned().unwrap()
    }

    #[test]
    fn signing_params_present_scans_the_param_map() {
        // A SIGNING_* param present.
        assert!(signing_params_present(&param_map(
            json!({ "SIGNING_REQUIRE": 1.0, "FOO": 2.0 })
        )));
        // No SIGNING_* param.
        assert!(!signing_params_present(&param_map(json!({ "FOO": 2.0 }))));
        // An empty map — no cache file, or an FC that has answered nothing yet.
        assert!(!signing_params_present(&serde_json::Map::new()));
        // A name that merely CONTAINS the prefix is not a signing param.
        assert!(!signing_params_present(&param_map(
            json!({ "FOO_SIGNING_X": 1.0 })
        )));
    }

    // ── counters: the golden parity fixture ──────────────────────────────────

    #[tokio::test]
    async fn counters_report_unmeasured_rather_than_zero() {
        // No frame observer exists, so a count of 0 would be a fabricated
        // measurement. The body must say nothing was observed.
        let body = serde_json::to_value(counters().await.0).unwrap();
        assert_eq!(
            body,
            json!({
                "observed": false,
                "tx_signed_count": Value::Null,
                "rx_signed_count": Value::Null,
                "last_signed_rx_at": Value::Null,
            })
        );
    }
}
