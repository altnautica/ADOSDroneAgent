use axum::body::to_bytes;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;

use super::*;

fn frame(batch: &Value) -> Vec<u8> {
    let body = rmp_serde::to_vec_named(batch).unwrap();
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

fn batch(camera: &str, age_ms: i64, crop: bool) -> Value {
    let mut b = json!({
        "model_id": "yolo", "camera_id": camera, "frame_id": 1,
        "ts_ms": mono_ms() - age_ms,
        "detections": [{"bbox": {"x": 1.0, "y": 2.0, "width": 3.0, "height": 4.0},
                        "class_label": "person", "confidence": 0.9, "track_id": null}],
    });
    if crop {
        b["crop_window"] = json!({"x": 0, "y": 0, "width": 10, "height": 10});
    }
    b
}

/// An engine socket that writes `frames` to every subscriber, then holds the
/// connection open.
fn engine(dir: &Path, frames: Vec<Vec<u8>>) -> PathBuf {
    let path = dir.join("vision-detections.sock");
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let frames = frames.clone();
            tokio::spawn(async move {
                for f in frames {
                    if conn.write_all(&f).await.is_err() {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });
    path
}

async fn body_of(r: Response) -> (StatusCode, Value) {
    let status = r.status();
    let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_latest_poll_serves_a_fresh_batch_and_marks_an_old_one_stale() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = engine(dir.path(), vec![frame(&batch("t-cam-a", 0, false))]);
    let (status, body) = body_of(latest_from(&fresh, None).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["available"], true);
    assert_eq!(body["camera_id"], "t-cam-a");
    assert_eq!(body["detections"][0]["class_label"], "person");

    let dir = tempfile::tempdir().unwrap();
    let stale = engine(dir.path(), vec![frame(&batch("t-cam-b", 5_000, false))]);
    let (_, body) = body_of(latest_from(&stale, None).await).await;
    assert_eq!(
        body,
        json!({"detections": [], "stale": true, "available": true})
    );
}

#[tokio::test]
async fn an_absent_engine_reads_as_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let (_, body) = body_of(latest_from(&dir.path().join("none.sock"), None).await).await;
    assert_eq!(body, json!({"detections": [], "available": false}));
}

#[tokio::test]
async fn a_camera_poll_waits_for_its_camera_and_carries_the_whole_frame() {
    // The replay is another camera's: the poll listens on for the asked one.
    let dir = tempfile::tempdir().unwrap();
    let first = engine(
        dir.path(),
        vec![
            frame(&batch("t-cam-c", 0, false)),
            frame(&batch("t-cam-d", 0, false)),
        ],
    );
    let (_, body) = body_of(latest_from(&first, Some("t-cam-d")).await).await;
    assert_eq!(body["camera_id"], "t-cam-d");

    // A crop-pass batch carries the newest whole-frame batch a poll saw.
    let dir = tempfile::tempdir().unwrap();
    let second = engine(
        dir.path(),
        vec![
            frame(&batch("t-cam-d", 0, false)),
            frame(&batch("t-cam-c", 0, true)),
        ],
    );
    let (_, body) = body_of(latest_from(&second, Some("t-cam-c")).await).await;
    assert_eq!(body["camera_id"], "t-cam-c");
    assert!(body["crop_window"].is_object(), "{body}");
    assert_eq!(body["full_frame"]["camera_id"], "t-cam-c");
    assert!(body["full_frame"].get("crop_window").is_none());
}

#[tokio::test]
async fn a_malformed_batch_is_a_bad_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let mut bad = 3u32.to_be_bytes().to_vec();
    bad.extend_from_slice(&[0xc1, 0xc1, 0xc1]);
    let sock = engine(dir.path(), vec![bad]);
    let (status, _) = body_of(latest_from(&sock, None).await).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

fn paired_state(dir: &Path) -> AppState {
    use ados_control_core::auth::PairingState;
    use ados_control_core::ipc::{LogdQueryClient, MavlinkIpcClient, StateIpcClient};
    use ados_control_core::state::PairingPaths;
    use std::sync::Arc;
    std::fs::write(
        dir.join("pairing.json"),
        r#"{"paired": true, "api_key": "k"}"#,
    )
    .unwrap();
    let paths = PairingPaths {
        config: dir.join("config.yaml"),
        pairing_json: dir.join("pairing.json"),
        wfb_key_dir: dir.join("wfb"),
        bind_state: dir.join("bind-state.json"),
        profile_conf: dir.join("profile.conf"),
        mesh_role: dir.join("mesh-role"),
        relay_secret: dir.join("relay-peer-secret"),
    };
    AppState::new(
        Arc::new(PairingState::with_path(dir.join("pairing.json"))),
        StateIpcClient::disconnected(),
        MavlinkIpcClient::new(dir.join("mavlink.sock")),
        LogdQueryClient::new(dir.join("logd.sock")),
        dir.join("board.json"),
        paths,
        Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
            dir.join("pin.json"),
        )),
        Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
            dir.join("mcp.json"),
        )),
    )
    .with_run_dir(dir.to_path_buf())
}

/// The status line of a WebSocket handshake to the real handler.
async fn handshake(addr: std::net::SocketAddr, protocol: Option<&str>) -> String {
    use tokio::io::AsyncReadExt;
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    let offer = protocol
        .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
        .unwrap_or_default();
    conn.write_all(
        format!(
            "GET /api/vision/detections/ws HTTP/1.1\r\nHost: node\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{offer}\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut buf = [0u8; 64];
    let n = conn.read(&mut buf).await.unwrap();
    String::from_utf8_lossy(&buf[..n])
        .lines()
        .next()
        .unwrap_or("")
        .to_string()
}

#[tokio::test]
async fn the_stream_admits_a_ticket_and_refuses_no_credential() {
    let dir = tempfile::tempdir().unwrap();
    let state = paired_state(dir.path());
    let router = axum::Router::new()
        .route("/api/vision/detections/ws", axum::routing::get(stream))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let token = ados_protocol::ws_ticket::WsTicketIssuer::from_api_key("k")
        .mint(SCOPE_VISION_DETECTIONS, 30)
        .unwrap()
        .token;
    let admitted = handshake(addr, Some(&format!("ados-ws-ticket, {token}"))).await;
    assert!(admitted.starts_with("HTTP/1.1 101"), "{admitted}");
    let refused = handshake(addr, None).await;
    assert!(!refused.starts_with("HTTP/1.1 101"), "{refused}");
    let other = ados_protocol::ws_ticket::WsTicketIssuer::from_api_key("k")
        .mint("nav.stream", 30)
        .unwrap()
        .token;
    let wrong_scope = handshake(addr, Some(&format!("ados-ws-ticket, {other}"))).await;
    assert!(!wrong_scope.starts_with("HTTP/1.1 101"), "{wrong_scope}");
}
