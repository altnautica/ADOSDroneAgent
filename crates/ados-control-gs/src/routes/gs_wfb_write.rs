//! Ground-station WFB radio-config write route.
//!
//! `PUT /api/v1/ground-station/wfb` stores the ground station's radio channel
//! under `video.wfb.channel`. The read view lives in
//! [`crate::routes::gs_status::get_wfb`] and reports the channel the radio is
//! actually tuned to; this write only changes the stored value, which the
//! receive services read on their own cadence.
//!
//! The body is `{"channel": <int>}`. The channel must be one of the standard
//! WFB channels ([`ados_protocol::wfb_status::STANDARD_CHANNELS`]); anything
//! else is a 400 before the file is touched. Any other field is refused with a
//! 400 rather than stored: nothing reads a stored `fec` or `bitrate_profile`
//! from here (the link FEC and MCS are set through `/api/video/config`), so
//! accepting them would report success for a setting with no effect. The
//! armed-interlock override field `force` is accepted and ignored here (the
//! front's interlock reads it).
//!
//! The merge goes through the shared config store, which preserves every other
//! key and the file's 0600 mode. The route has no other effect, so a failed
//! write is a 500 `{channel, persisted: false, persist_error}` and a clean one
//! is `{channel, persisted: true}`.
//!
//! Like every ground-station route, this first gates on the resolved profile
//! being a ground station and returns
//! `404 {"detail":{"error":{"code":"E_PROFILE_MISMATCH"}}}` on a drone.

use std::path::Path;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

use ados_control_core::config_store::{section_path, update_config};
use ados_control_core::state::AppState;

/// A 400 with the `{detail:{error:{code,message}}}` shape the ground-station
/// routes use.
fn bad_request(code: &str, message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"detail": {"error": {"code": code, "message": message.into()}}})),
    )
        .into_response()
}

/// `PUT /api/v1/ground-station/wfb` → `{channel, persisted[, persist_error]}`.
pub async fn put_ground_station_wfb(
    State(state): State<AppState>,
    Json(body): Json<Map<String, Value>>,
) -> crate::routes::wire::Reply<WfbChannelWrite> {
    put_wfb_at(&state.paths.config, &body)
}

/// `PUT /wfb`: the stored channel and whether it reached the config. The same
/// body answers a write fault, with status 500 and `persist_error`.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct WfbChannelWrite {
    pub channel: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persist_error: Option<String>,
    pub persisted: bool,
}

/// Validate the body and persist the channel, against an explicit config path.
fn put_wfb_at(
    config_path: &Path,
    body: &Map<String, Value>,
) -> crate::routes::wire::Reply<WfbChannelWrite> {
    let unsupported: Vec<&str> = body
        .keys()
        .map(String::as_str)
        .filter(|k| !matches!(*k, "channel" | "force"))
        .collect();
    if !unsupported.is_empty() {
        return Err(bad_request(
            "E_UNSUPPORTED_FIELD",
            format!(
                "Only `channel` can be set here; not stored: {}",
                unsupported.join(", ")
            ),
        ));
    }
    let channel = match body.get("channel") {
        Some(v) => match v.as_i64() {
            Some(ch) if ados_protocol::wfb_status::get_channel(ch).is_some() => ch,
            _ => {
                let allowed: Vec<String> = ados_protocol::wfb_status::STANDARD_CHANNELS
                    .iter()
                    .map(|c| c.channel_number.to_string())
                    .collect();
                return Err(bad_request(
                    "E_INVALID_CHANNEL",
                    format!("channel must be one of {}", allowed.join(", ")),
                ));
            }
        },
        None => return Err(bad_request("E_INVALID_CHANNEL", "channel is required")),
    };

    let outcome = update_config(config_path, |root| {
        section_path(root, &["video", "wfb"]).insert(
            serde_norway::Value::String("channel".to_string()),
            serde_norway::Value::Number(channel.into()),
        );
        Ok(())
    });
    match outcome {
        Ok(_) => Ok(Json(WfbChannelWrite {
            channel,
            persist_error: None,
            persisted: true,
        })),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(WfbChannelWrite {
                channel,
                persist_error: Some(e.to_string()),
                persisted: false,
            }),
        )
            .into_response()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn body_json(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn body(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[tokio::test]
    async fn a_standard_channel_is_stored_and_the_rest_of_the_file_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(
            &cfg,
            "agent:\n  name: gs-1\nvideo:\n  wfb:\n    channel: 149\n",
        )
        .unwrap();

        let resp = put_wfb_at(&cfg, &body(json!({"channel": 161, "force": true}))).into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            body_json(resp).await,
            json!({"channel": 161, "persisted": true})
        );
        let parsed: serde_norway::Value =
            serde_norway::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        let wfb = parsed.get("video").and_then(|v| v.get("wfb")).unwrap();
        assert_eq!(wfb.get("channel").and_then(|c| c.as_i64()), Some(161));
        assert_eq!(
            parsed
                .get("agent")
                .and_then(|a| a.get("name"))
                .and_then(|n| n.as_str()),
            Some("gs-1")
        );
    }

    #[tokio::test]
    async fn an_off_table_channel_or_an_unconsumed_field_is_refused_unwritten() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(&cfg, "video:\n  wfb:\n    channel: 149\n").unwrap();

        for bad in [
            json!({"channel": 0}),
            json!({"channel": 14}),
            json!({"channel": "149"}),
            json!({}),
            json!({"channel": 157, "fec": "8/12"}),
            json!({"bitrate_profile": "long-range"}),
        ] {
            let resp = put_wfb_at(&cfg, &body(bad.clone())).into_response();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{bad}");
        }
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            "video:\n  wfb:\n    channel: 149\n",
            "a refused write leaves the file alone"
        );
    }

    #[tokio::test]
    async fn a_write_fault_is_a_server_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let cfg = blocker.join("config.yaml");
        let resp = put_wfb_at(&cfg, &body(json!({"channel": 157}))).into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let b = body_json(resp).await;
        assert_eq!(b["persisted"], json!(false));
        assert!(b["persist_error"].as_str().is_some());
    }
}
