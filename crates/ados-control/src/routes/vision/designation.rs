//! `POST /api/vision/designate`: lock a camera's follow target onto what the
//! operator picked.
//!
//! The route builds a `vision.designate_track` request and runs it against
//! `/run/ados/vision.sock` through [`VisionIpcClient`]; an absent socket
//! (vision disabled, or the engine not up) maps to a 503, so a designate is
//! never silently dropped.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use rmpv::Value;
use serde::Deserialize;

use ados_control_core::ipc::vision_client::VisionError;
use ados_control_core::ipc::VisionIpcClient;
use ados_control_core::routes::detail;
use ados_control_core::state::AppState;

use super::Designated;

/// The engine's refusals that say the pick is fine and the engine's state does
/// not allow it: the tracker is off, or the named track left the picture.
const CONFLICTS: [&str; 2] = ["tracker_off", "track_gone"];

/// A pixel-space box the operator picked (origin top-left, in the frame's own
/// resolution), matching `ados_protocol::framebus::BoundingBox`.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BboxBody {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The `POST /api/vision/designate` body.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DesignateBody {
    /// The camera whose tracker to lock.
    pub camera_id: String,
    /// The box to lock onto.
    pub bbox: BboxBody,
    /// The track the operator picked. The lock then lands on that track where
    /// it is now, not on whoever stands in `bbox`; a track no longer in view is
    /// a 409 `track_gone`.
    #[serde(default)]
    pub track_id: Option<u64>,
    /// Optional label/confidence carried through to the seeded detection. The
    /// operator's pick overrides the auto-lock regardless of confidence.
    #[serde(default)]
    pub class_label: Option<String>,
    #[serde(default)]
    pub confidence: Option<f32>,
}

/// `POST /api/vision/designate` — lock the camera's follow target onto a box,
/// or onto the track it names.
#[allow(clippy::result_large_err)]
pub async fn designate(
    State(_state): State<AppState>,
    Json(req): Json<DesignateBody>,
) -> Result<Json<Designated>, Response> {
    designate_via(&VisionIpcClient::default_socket(), req).await
}

fn request_args(req: &DesignateBody) -> Value {
    let num = |k: &str, v: f32| (Value::from(k), Value::F32(v));
    let mut args = vec![
        (
            Value::from("camera_id"),
            Value::from(req.camera_id.as_str()),
        ),
        (
            Value::from("bbox"),
            Value::Map(vec![
                num("x", req.bbox.x),
                num("y", req.bbox.y),
                num("width", req.bbox.width),
                num("height", req.bbox.height),
            ]),
        ),
    ];
    if let Some(id) = req.track_id {
        args.push((Value::from("track_id"), Value::from(id)));
    }
    if let Some(label) = &req.class_label {
        args.push((Value::from("class_label"), Value::from(label.as_str())));
    }
    if let Some(conf) = req.confidence {
        args.push(num("confidence", conf));
    }
    Value::Map(args)
}

/// The designate route against a given engine socket. A request the engine
/// rejects is a 400, one its state does not allow a 409 with the reason; an
/// unreachable engine is a 503.
#[allow(clippy::result_large_err)]
async fn designate_via(
    client: &VisionIpcClient,
    req: DesignateBody,
) -> Result<Json<Designated>, Response> {
    match client.designate_track(request_args(&req)).await {
        Ok(resp) => {
            let get = |key: &str| {
                resp.as_map()?
                    .iter()
                    .find(|(k, _)| k.as_str() == Some(key))
                    .map(|(_, v)| v)
            };
            Ok(Json(Designated {
                camera_id: req.camera_id,
                designated: get("designated").and_then(Value::as_bool).unwrap_or(false),
                track_id: get("track_id").and_then(Value::as_u64),
            }))
        }
        Err(VisionError::Rpc(msg)) => {
            let status = if CONFLICTS.contains(&msg.as_str()) {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            Err(detail(status, msg))
        }
        Err(e) => Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("vision engine unavailable: {e}"),
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ados_protocol::frame::{decode_len, HEADER_SIZE, PLUGIN_MAX_FRAME};
    use ados_protocol::plugin::{Envelope, PROTOCOL_VERSION};
    use ados_protocol::vision_rpc::{self, DesignateTrack};
    use axum::response::IntoResponse;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Send `body` to a one-request engine that answers with `answer`; the
    /// route's status and JSON, and the request the engine decoded.
    async fn pick(
        body: serde_json::Value,
        answer: Result<Value, &str>,
    ) -> (StatusCode, serde_json::Value, DesignateTrack) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vision.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (args, error) = match answer {
            Ok(args) => (args, None),
            Err(e) => (Value::Map(Vec::new()), Some(e.to_string())),
        };
        let engine = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut header = [0u8; HEADER_SIZE];
            conn.read_exact(&mut header).await.unwrap();
            let mut buf = vec![0u8; decode_len(header, PLUGIN_MAX_FRAME, false).unwrap()];
            conn.read_exact(&mut buf).await.unwrap();
            let req = Envelope::from_msgpack(&buf).unwrap();
            let decoded = vision_rpc::decode_designate_track(&req.args).unwrap();
            let reply = Envelope {
                version: PROTOCOL_VERSION,
                kind: "response".to_string(),
                method: req.method,
                capability: String::new(),
                args,
                request_id: req.request_id,
                token: String::new(),
                error,
            };
            conn.write_all(&reply.encode_frame().unwrap())
                .await
                .unwrap();
            conn.flush().await.unwrap();
            decoded
        });
        let req: DesignateBody = serde_json::from_value(body).unwrap();
        let resp = designate_via(&VisionIpcClient::new(path), req)
            .await
            .into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap(),
            engine.await.unwrap(),
        )
    }

    fn body() -> serde_json::Value {
        json!({"camera_id": "main", "bbox": {"x": 1, "y": 2, "width": 30, "height": 60},
               "track_id": 12, "class_label": "person"})
    }

    #[tokio::test]
    async fn a_picked_track_reaches_the_engine_with_its_box() {
        let reply = Value::Map(vec![
            (Value::from("designated"), Value::Boolean(true)),
            (Value::from("track_id"), Value::from(31)),
        ]);
        let (status, answer, sent) = pick(body(), Ok(reply)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            answer,
            json!({"camera_id": "main", "designated": true, "track_id": 31})
        );
        assert_eq!(sent.track_id, Some(12));
        assert_eq!(sent.target.bbox.unwrap().height, 60.0);
        assert_eq!(sent.target.class_label, "person");
        // The operator's own pick never asks to continue one.
        assert!(!sent.continues);
    }

    #[tokio::test]
    async fn a_refusal_of_the_engines_state_is_a_conflict_and_a_bad_request_is_not() {
        for (reason, want) in [
            ("tracker_off", StatusCode::CONFLICT),
            ("track_gone", StatusCode::CONFLICT),
            ("no camera main on this node", StatusCode::BAD_REQUEST),
        ] {
            let (status, answer, _) = pick(body(), Err(reason)).await;
            assert_eq!(status, want, "{reason}");
            assert_eq!(answer["detail"], reason);
        }
    }

    #[tokio::test]
    async fn an_absent_engine_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let client = VisionIpcClient::new(dir.path().join("absent.sock"));
        let req: DesignateBody = serde_json::from_value(body()).unwrap();
        let resp = designate_via(&client, req).await.into_response();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
