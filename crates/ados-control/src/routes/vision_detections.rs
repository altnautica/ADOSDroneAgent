//! Live vision detections, bridged from the engine's broadcast socket.
//!
//! The vision engine re-publishes every `DetectionBatch` onto
//! `vision-detections.sock` as length-prefixed msgpack (4-byte big-endian
//! length, then a named map), and replays its newest batch to each new
//! subscriber. Two routes read it, forwarding each batch as JSON with the
//! contract's field names (`model_id`, `camera_id`, `frame_id`, `ts_ms`,
//! `detections[]`, and `crop_window` on a crop-pass batch):
//!
//! * `WS /api/vision/detections/ws` (ticket scope `vision.detections`):
//!   downlink only. A batch older than [`MAX_AGE_MS`] (the replay of a camera
//!   that stopped) is never sent as current. When the engine socket cannot be
//!   reached the stream closes `1011` with `{"available":false,...}`, so "vision
//!   off" never reads as "nothing detected".
//! * `GET /api/vision/detections/latest[?camera_id=]`: one read per call, for
//!   a caller that cannot hold a WebSocket (the ground station's radio relay
//!   tunnels one request and response at a time). With `camera_id`, the
//!   newest batch of that camera: when the replay is another camera's, the
//!   poll listens up to [`CAMERA_WAIT`] for one. A crop-pass batch carries its
//!   camera's newest whole-frame batch as `full_frame` while that is fresh.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ados_protocol::local_socket::UnixStream;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use ados_control_core::routes::detail;
use ados_control_core::routes::ws::{
    caller_of, client_still_open, close_frame, decide_ws_auth, send_bounded, upgrade_with,
    ws_reject,
};
use ados_control_core::state::AppState;
use ados_protocol::pairing_posture::CallerClass;

/// The ticket scope the stream requires.
pub const SCOPE_VISION_DETECTIONS: &str = "vision.detections";

/// A batch older than this, by its `ts_ms` capture time, is not current.
const MAX_AGE_MS: i64 = 1000;
/// How long a `camera_id` poll listens for that camera's batch.
const CAMERA_WAIT: Duration = Duration::from_millis(500);
/// Bound on connecting to and on each read of the engine socket in a poll.
const POLL_IO_TIMEOUT: Duration = Duration::from_secs(1);
/// The largest batch frame accepted.
const MAX_FRAME: usize = 1024 * 1024;
/// Connect attempts the stream makes while the engine comes up.
const CONNECT_ATTEMPTS: u32 = 5;
const CONNECT_RETRY: Duration = Duration::from_millis(500);
/// The close reason when the engine socket cannot be reached.
const UNAVAILABLE_CLOSE_REASON: &str =
    r#"{"available":false,"error":"E_VISION_DETECTIONS_UNAVAILABLE"}"#;

/// The newest batch seen per camera, and the newest whole-frame (no
/// `crop_window`) batch per camera, fed by every poll. The engine replays only
/// its single newest batch, whichever camera made it.
#[derive(Default)]
struct Seen {
    latest: HashMap<String, Value>,
    full: HashMap<String, Value>,
}

static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

fn seen() -> std::sync::MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The engine's broadcast socket under the run dir.
fn detections_socket(app: &AppState) -> PathBuf {
    app.paths.run_dir.join("vision-detections.sock")
}

/// Host CLOCK_MONOTONIC in milliseconds, the clock `ts_ms` is stamped on.
fn mono_ms() -> i64 {
    i64::try_from(ados_protocol::framebus::mono_ns() / 1_000_000).unwrap_or(i64::MAX)
}

fn is_fresh(batch: &Value) -> bool {
    batch
        .get("ts_ms")
        .and_then(Value::as_i64)
        .is_some_and(|ts| mono_ms() - ts <= MAX_AGE_MS)
}

/// One frame read off the broadcast.
enum Frame {
    /// A detection batch (a msgpack map).
    Batch(Value),
    /// A body that is not a msgpack map.
    Malformed,
    /// A length of zero or past [`MAX_FRAME`]: the stream cannot be resynced.
    BadLength,
}

/// Read one frame; `Err` when the socket ended.
async fn read_batch(engine: &mut UnixStream) -> std::io::Result<Frame> {
    let mut header = [0u8; 4];
    engine.read_exact(&mut header).await?;
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME {
        tracing::warn!(length = len, "vision_detections_bad_frame_len");
        return Ok(Frame::BadLength);
    }
    let mut body = vec![0u8; len];
    engine.read_exact(&mut body).await?;
    Ok(match rmp_serde::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => Frame::Batch(v),
        _ => Frame::Malformed,
    })
}

/// Keep `batch` as its camera's newest, unless a newer one is held.
fn remember(batch: &Value) {
    let (Some(camera), Some(ts)) = (
        batch.get("camera_id").and_then(Value::as_str),
        batch.get("ts_ms").and_then(Value::as_i64),
    ) else {
        return;
    };
    let whole_frame = batch.get("crop_window").is_none_or(Value::is_null);
    let mut seen = seen();
    let keep = |held: Option<&Value>| {
        held.is_none_or(|h| h.get("ts_ms").and_then(Value::as_i64).unwrap_or(-1) <= ts)
    };
    if keep(seen.latest.get(camera)) {
        seen.latest.insert(camera.to_string(), batch.clone());
    }
    if whole_frame && keep(seen.full.get(camera)) {
        seen.full.insert(camera.to_string(), batch.clone());
    }
}

/// The reply for `batch`: it, if fresh, else the stale empty shape.
fn current(batch: Option<Value>) -> Value {
    let Some(mut batch) = batch.filter(is_fresh) else {
        return json!({"detections": [], "stale": true, "available": true});
    };
    let cropped = batch.get("crop_window").is_some_and(|c| !c.is_null());
    let full = batch
        .get("camera_id")
        .and_then(Value::as_str)
        .filter(|_| cropped)
        .and_then(|camera| seen().full.get(camera).cloned())
        .filter(is_fresh);
    if let Some(obj) = batch.as_object_mut() {
        obj.insert("available".into(), Value::Bool(true));
        if let Some(full) = full {
            obj.insert("full_frame".into(), full);
        }
    }
    batch
}

#[derive(Debug, Deserialize)]
pub struct LatestQuery {
    #[serde(default)]
    camera_id: Option<String>,
}

/// `GET /api/vision/detections/latest`.
pub async fn latest(State(app): State<AppState>, Query(q): Query<LatestQuery>) -> Response {
    latest_from(&detections_socket(&app), q.camera_id.as_deref()).await
}

async fn latest_from(socket: &Path, camera_id: Option<&str>) -> Response {
    let unavailable = || Json(json!({"detections": [], "available": false})).into_response();
    let Ok(Ok(mut engine)) =
        tokio::time::timeout(POLL_IO_TIMEOUT, UnixStream::connect(socket)).await
    else {
        return unavailable();
    };
    let batch = match tokio::time::timeout(POLL_IO_TIMEOUT, read_batch(&mut engine)).await {
        Ok(Ok(Frame::Batch(batch))) => batch,
        Ok(Ok(Frame::Malformed)) => {
            return detail(StatusCode::BAD_GATEWAY, "malformed detection batch")
        }
        Ok(Ok(Frame::BadLength)) => {
            return Json(json!({"detections": [], "available": true})).into_response()
        }
        _ => return unavailable(),
    };
    remember(&batch);
    let Some(camera_id) = camera_id else {
        return Json(current(Some(batch))).into_response();
    };
    let deadline = Instant::now() + CAMERA_WAIT;
    let mut newest = batch;
    while newest.get("camera_id").and_then(Value::as_str) != Some(camera_id) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, read_batch(&mut engine)).await {
            Ok(Ok(Frame::Batch(b))) => {
                remember(&b);
                newest = b;
            }
            Ok(Ok(Frame::Malformed)) => {
                return detail(StatusCode::BAD_GATEWAY, "malformed detection batch")
            }
            _ => break,
        }
    }
    let held = seen().latest.get(camera_id).cloned();
    Json(current(held)).into_response()
}

/// `WS /api/vision/detections/ws`.
pub async fn stream(
    State(app): State<AppState>,
    headers: HeaderMap,
    caller: Option<Extension<CallerClass>>,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = decide_ws_auth(&app, &headers, SCOPE_VISION_DETECTIONS, caller_of(caller));
    let Some((ws, _auth)) = upgrade_with(ws, auth) else {
        return ws_reject();
    };
    let socket = detections_socket(&app);
    ws.on_upgrade(move |ws| stream_loop(ws, socket))
}

async fn connect_with_retry(socket: &Path) -> std::io::Result<UnixStream> {
    let mut attempt = 1;
    loop {
        match UnixStream::connect(socket).await {
            Ok(s) => return Ok(s),
            Err(e) if attempt >= CONNECT_ATTEMPTS => return Err(e),
            Err(_) => {
                attempt += 1;
                tokio::time::sleep(CONNECT_RETRY).await;
            }
        }
    }
}

/// Forward fresh batches until either side ends. The engine socket is read on
/// its own task (a frame read is never cut off mid-frame by a client frame);
/// client frames are read only to notice a disconnect, which ends the stream
/// and releases the engine socket even when no batch is flowing.
async fn stream_loop(mut ws: WebSocket, socket: PathBuf) {
    let mut engine = match connect_with_retry(&socket).await {
        Ok(s) => s,
        Err(e) => {
            tracing::info!(path = %socket.display(), error = %e, "vision_detections_sock_unavailable");
            let close = close_frame(1011, UNAVAILABLE_CLOSE_REASON);
            let _ = send_bounded(&mut ws, Message::Close(Some(close))).await;
            return;
        }
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(8);
    let reader = tokio::spawn(async move {
        loop {
            match read_batch(&mut engine).await {
                Ok(Frame::Batch(batch)) if is_fresh(&batch) => {
                    let Ok(text) = serde_json::to_string(&batch) else {
                        continue;
                    };
                    if tx.send(text).await.is_err() {
                        return;
                    }
                }
                Ok(Frame::Batch(_) | Frame::Malformed) => {}
                Ok(Frame::BadLength) | Err(_) => return,
            }
        }
    });
    loop {
        tokio::select! {
            text = rx.recv() => match text {
                Some(text) => {
                    if !send_bounded(&mut ws, Message::Text(text.into())).await {
                        break;
                    }
                }
                None => break,
            },
            incoming = ws.recv() => {
                if !client_still_open(&incoming) {
                    break;
                }
            }
        }
    }
    reader.abort();
    let _ = send_bounded(&mut ws, Message::Close(None)).await;
}

#[cfg(all(test, unix))]
#[path = "vision_detections_tests.rs"]
mod tests;
