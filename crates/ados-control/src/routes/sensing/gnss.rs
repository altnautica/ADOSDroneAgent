//! `GET /api/v1/gnss`, `PUT /api/v1/gnss/base` and `POST /api/v1/gnss/rtcm`.
//!
//! The read serves the `ados-gnss` sidecar. The base write is applied live by
//! `ados-gnss` over its command socket and, once the service accepts it, saved
//! as `gnss.base` in the agent config so the next start applies it again. The
//! RTCM write publishes the bytes on the sensor bus, where the MAVLink router
//! injects them to the flight controller as `GPS_RTCM_DATA` (and a sensor hub
//! forwards them to its receiver); the reply counts the `GPS_RTCM_DATA`
//! fragments that makes.

use std::path::Path;
use std::time::{Duration, SystemTime};

use ados_protocol::commands::GnssCommand;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

use ados_rtcm as rtcm;
use ados_sensorbus::{BusFrame, Kind, Origin};

use super::{fresh_map, with_present, SensingPaths};
use ados_config::store::{section_path, update_config};
use ados_control_core::state::AppState;

/// How long the GNSS service has to answer a base command.
const CMD_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn get_gnss(State(state): State<AppState>) -> Json<Value> {
    Json(gnss_body(
        &SensingPaths::from_state(&state),
        SystemTime::now(),
    ))
}

pub(crate) fn gnss_body(paths: &SensingPaths, now: SystemTime) -> Value {
    match fresh_map(paths, "gnss", now) {
        Some(m) => with_present(true, m),
        None => {
            let mut rest = Map::new();
            rest.insert("receivers".into(), json!([]));
            rest.insert("base".into(), Value::Null);
            rest.insert("heading".into(), Value::Null);
            with_present(false, rest)
        }
    }
}

fn err(status: StatusCode, code: &str, detail: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"error": code, "detail": detail.into()})),
    )
        .into_response()
}

pub async fn put_base(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    put_base_at(
        &SensingPaths::from_state(&state).registered("gnss-cmd"),
        &state.pairing_paths.config,
        body,
    )
    .await
}

pub(crate) async fn put_base_at(sock: &Path, config_path: &Path, body: Value) -> Response {
    if !matches!(
        body.get("mode").and_then(Value::as_str),
        Some("off" | "survey" | "fixed")
    ) {
        return err(
            StatusCode::BAD_REQUEST,
            "E_GNSS_BAD_REQUEST",
            "mode must be off, survey or fixed",
        );
    }
    let request = GnssCommand::SetBase {
        base: Some(body.clone()),
    };
    let Ok(reply) = ados_control_core::ipc::cmd::roundtrip(sock, &request, CMD_TIMEOUT).await
    else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "E_GNSS_UNAVAILABLE",
            "the GNSS service is not running",
        );
    };
    if reply["ok"] != true {
        let code = reply["error"].as_str().unwrap_or("E_GNSS_BAD_REQUEST");
        let status = match code {
            "E_GNSS_NO_RECEIVER" | "E_GNSS_UNSUPPORTED" => StatusCode::CONFLICT,
            _ => StatusCode::BAD_REQUEST,
        };
        return err(status, code, reply["detail"].as_str().unwrap_or_default());
    }
    let base = reply["base"].clone();
    if let Err(e) = persist_base(config_path, &base_keys(&body, &base)) {
        tracing::warn!(error = %e, "gnss_base_config_write_failed");
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_CONFIG_WRITE",
            format!("the base mode is active on the receiver but was not saved: {e}"),
        );
    }
    Json(base).into_response()
}

/// The `gnss.base` keys an accepted write saves: the mode, plus the survey
/// settings the service applied (it fills any the request left out) or the
/// fixed position. Keys of the other modes are left as they are.
pub(crate) fn base_keys(req: &Value, base: &Value) -> Map<String, Value> {
    let mut keys = Map::new();
    let mode = req["mode"].as_str().unwrap_or("off");
    keys.insert("mode".into(), json!(mode));
    match mode {
        "survey" => {
            keys.insert("min_dur_s".into(), base["min_dur_s"].clone());
            keys.insert("accuracy_m".into(), base["target_accuracy_m"].clone());
        }
        "fixed" => {
            for k in ["lat_deg", "lon_deg", "h_ellipsoid_m"] {
                keys.insert(k.into(), req[k].clone());
            }
        }
        _ => {}
    }
    keys
}

fn persist_base(config_path: &Path, keys: &Map<String, Value>) -> Result<bool, String> {
    use serde_norway::Value as Yaml;
    update_config(config_path, |root| {
        let section = section_path(root, &["gnss", "base"]);
        for (k, v) in keys {
            let v = serde_norway::to_value(v).map_err(|e| e.to_string())?;
            section.insert(Yaml::String(k.clone()), v);
        }
        Ok(())
    })
    .map(|w| w.wrote)
    .map_err(|e| e.to_string())
}

/// `POST /api/v1/gnss/rtcm` answer: the bytes went on the sensor bus as this
/// many `GPS_RTCM_DATA` fragments. Fields in sorted wire order.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct RtcmAccepted {
    pub fragments: usize,
    pub ok: bool,
}

#[allow(clippy::result_large_err)]
pub async fn post_rtcm(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Result<Json<RtcmAccepted>, Response> {
    let sock = SensingPaths::from_state(&state).registered("sensor-bus");
    post_rtcm_at(&sock, &body).await
}

#[allow(clippy::result_large_err)]
pub(crate) async fn post_rtcm_at(sock: &Path, body: &[u8]) -> Result<Json<RtcmAccepted>, Response> {
    if body.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "E_RTCM_EMPTY", "empty body"));
    }
    let fragments = match rtcm::fragment_count(body) {
        Ok(0) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "E_RTCM_INVALID",
                "the body holds no CRC-valid RTCM3 frame",
            ))
        }
        Ok(n) => n,
        Err(e) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "E_RTCM_TOO_LONG",
                e.to_string(),
            ))
        }
    };
    let frame = BusFrame::new(Kind::Rtcm, "rest", Origin::Host, body.to_vec());
    if let Err(e) = ados_sensorbus::publish_once(sock, &frame).await {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "E_SENSOR_BUS_DOWN",
            format!("the sensor bus is not reachable: {e}"),
        ));
    }
    Ok(Json(RtcmAccepted {
        fragments,
        ok: true,
    }))
}

#[cfg(all(test, unix))]
#[path = "gnss_tests.rs"]
mod tests;
