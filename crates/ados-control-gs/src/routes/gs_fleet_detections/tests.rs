use super::upstream::{listen, Drone};
use super::*;
use crate::routes::gs_fleet_members::lane::Lane;
use crate::routes::gs_fleet_members::tests::{drone_at, signing_drone, slot, until};
use crate::routes::gs_fleet_members::FleetControl;
use crate::routes::gs_fleet_slot::test_drone;
use ados_groundlink::FleetSlot;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// The leases a drone was asked for, in order: `(camera, owner, seconds)`.
type Leases = Arc<Mutex<Vec<(String, String, u64)>>>;

fn leases_of(log: &Leases, owner: &str) -> Vec<(String, u64)> {
    let log = log.lock();
    log.iter()
        .filter(|(_, o, _)| o == owner)
        .map(|(camera, _, hold)| (camera.clone(), *hold))
        .collect()
}

/// A drone that streams `batch` five times a second to anyone with its key and
/// whose engine runs one camera called `camera`.
async fn fake_drone(n: u8, camera: &'static str, batch: &'static str) -> (Drone, Leases) {
    let id = format!("drone-{n:04}");
    let leases: Leases = Arc::default();
    let log = Arc::clone(&leases);
    let key = format!("key-{id}");
    let stream = get(move |headers: HeaderMap, ws: WebSocketUpgrade| async move {
        if headers.get("x-ados-key").and_then(|k| k.to_str().ok()) != Some(key.as_str()) {
            return ws_reject();
        }
        ws.on_upgrade(move |mut socket| async move {
            let beat = Message::Text(ados_control_core::routes::ws::KEEPALIVE_FRAME.into());
            let _ = socket.send(beat).await;
            while socket.send(Message::Text(batch.into())).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
    });
    let demand = post(move |Json(body): Json<Value>| async move {
        let text = |key: &str| body[key].as_str().unwrap().to_string();
        if body["camera_id"] != camera {
            return axum::http::StatusCode::BAD_REQUEST;
        }
        let hold = body["hold_s"].as_u64().unwrap();
        log.lock().push((text("camera_id"), text("owner"), hold));
        axum::http::StatusCode::OK
    });
    let status = get(move || async move {
        Json(
            json!({"detection": {"mode": "on_demand", "cameras": {(camera): {"detecting": false}}}}),
        )
    });
    let app = Router::new()
        .route("/api/vision/detections/ws", stream)
        .route("/api/vision/demand", demand)
        .route("/api/vision/status", status);
    let peer = drone_at(&id, app).await;
    let drone = Drone {
        slot: slot(n, &id),
        lane: Lane::Lan(Default::default(), peer, None),
    };
    (drone, leases)
}

/// Run the fan-in over `drones` and the radio batches on `socket`.
fn start(drones: Vec<Drone>, socket: std::path::PathBuf) -> Arc<FleetControl> {
    let control = Arc::new(FleetControl::default());
    tokio::spawn(listen(Arc::clone(&control), move || drones.clone(), socket));
    control
}

async fn next(listener: &mut Listener<'_>) -> String {
    tokio::time::timeout(Duration::from_secs(5), listener.frames.recv())
        .await
        .expect("a frame in time")
        .expect("the hub is open")
        .to_string()
}

#[tokio::test]
async fn two_drones_fan_in_unchanged_and_the_last_client_ends_it() {
    // The key order and the number form are the drone's own.
    const ONE: &str = r#"{"v":4,"ts_ms":10,"detections":[{"confidence":0.50}]}"#;
    const TWO: &str = r#"{"v":4,"detections":[],"ts_ms":11}"#;
    let (one, one_leases) = fake_drone(1, "main", ONE).await;
    let (two, two_leases) = fake_drone(2, "front", TWO).await;
    let control = start(vec![one, two], "/nonexistent/fleet-detections.sock".into());
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(one_leases.lock().is_empty(), "nobody listens yet");

    let mut wall = control.detections.listen();
    let popout = control.detections.listen();
    let mut seen = std::collections::BTreeSet::new();
    while seen.len() < 2 {
        seen.insert(next(&mut wall).await);
    }
    let frame = |id: &str, batch: &str| format!(r#"{{"batch":{batch},"device_id":"{id}"}}"#);
    let expected = [frame("drone-0001", ONE), frame("drone-0002", TWO)];
    assert_eq!(seen, expected.into());

    until("both leases", || {
        !leases_of(&one_leases, "fleet-gs").is_empty()
            && !leases_of(&two_leases, "fleet-gs").is_empty()
    })
    .await;
    assert_eq!(leases_of(&one_leases, "fleet-gs")[0], ("main".into(), 30));
    assert_eq!(leases_of(&two_leases, "fleet-gs")[0], ("front".into(), 30));
    // Boxes that come over the hotspot must not also cost airtime.
    assert_eq!(leases_of(&one_leases, "ground-radio"), [("main".into(), 0)]);
    assert!(control.detections.totals()["drone-0001"] > 0);

    drop(wall);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        leases_of(&one_leases, "fleet-gs").len(),
        1,
        "one still listens"
    );
    drop(popout);
    until("both releases", || {
        leases_of(&one_leases, "fleet-gs").last() == Some(&("main".into(), 0))
            && leases_of(&two_leases, "fleet-gs").last() == Some(&("front".into(), 0))
    })
    .await;
    until("nobody heard", || control.detections.totals().is_empty()).await;
}

#[tokio::test]
async fn a_radio_drone_is_asked_over_the_relay_and_its_batches_join_in() {
    use ados_protocol::detections_radio::SlotBatch;
    use ados_protocol::framebus::{DetectionBatch, VISION_DETECTION_VERSION};
    use tokio::io::AsyncWriteExt;

    let radio = test_drone::spawn("drone-0003", Some(test_drone::SECRET)).await;
    let registered = FleetSlot {
        relay_secret: Some(test_drone::SECRET.into()),
        lan: None,
        ..slot(3, "drone-0003")
    };
    let drone = Drone {
        lane: Lane::Radio(Arc::clone(&radio.proxy), registered.clone()),
        slot: registered,
    };
    let batch: DetectionBatch = serde_json::from_value(json!({
        "v": VISION_DETECTION_VERSION, "model_id": "yolo", "camera_id": "main",
        "frame_id": 1, "ts_ms": 5, "detections": [],
    }))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("fleet-detections.sock");
    let plane = tokio::net::UnixListener::bind(&socket).unwrap();
    let frame = SlotBatch {
        slot: 3,
        batch: batch.clone(),
    }
    .to_msgpack()
    .unwrap();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = plane.accept().await {
            loop {
                let len = (frame.len() as u32).to_be_bytes();
                if client.write_all(&len).await.is_err() || client.write_all(&frame).await.is_err()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    });

    let control = start(vec![drone], socket);
    let mut client = control.detections.listen();
    let got: Value = serde_json::from_str(&next(&mut client).await).unwrap();
    assert_eq!(got["device_id"], "drone-0003");
    assert_eq!(got["batch"], serde_json::to_value(&batch).unwrap());

    let asked = |hold: u64| {
        let want = json!({"camera_id": "main", "hold_s": hold, "owner": "ground-radio"});
        let seen = radio.seen.lock();
        seen.iter().any(|call| {
            call.status == 200
                && call.path == b"/api/vision/demand"
                && serde_json::from_slice::<Value>(&call.body).unwrap() == want
        })
    };
    until("the radio lease", || asked(60)).await;
    drop(client);
    until("the radio release", || asked(0)).await;
}

/// The key on the handshake opens the stream of a drone that takes only signed
/// writes, through the agent's own edge; only its lease is refused.
#[tokio::test]
async fn a_signing_drones_boxes_still_arrive() {
    const BATCH: &str = r#"{"v":4,"detections":[]}"#;
    let stream = get(|headers: HeaderMap, ws: WebSocketUpgrade| async move {
        assert_eq!(headers["x-ados-key"], "key-drone-0001");
        ws.on_upgrade(|mut socket| async move {
            // What is not a batch is dropped.
            for other in [r#"{"v":4}"#, r#"{"v":3,"detections":[]}"#, "x\"},{"] {
                let _ = socket.send(Message::Text(other.into())).await;
            }
            while socket.send(Message::Text(BATCH.into())).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    });
    let app = Router::new()
        .route("/api/vision/detections/ws", stream)
        .route(
            "/api/vision/demand",
            post(|| async { panic!("an unsigned write got through") }),
        );
    let (peer, writes, _dir) = signing_drone("drone-0001", app).await;
    let drone = Drone {
        slot: slot(1, "drone-0001"),
        lane: Lane::Lan(Default::default(), peer, None),
    };
    let control = start(vec![drone], "/nonexistent/fleet-detections.sock".into());
    let mut client = control.detections.listen();
    for _ in 0..3 {
        let frame = next(&mut client).await;
        let whole = format!(r#"{{"batch":{BATCH},"device_id":"drone-0001"}}"#);
        assert_eq!(frame, whole);
    }
    assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_message_too_large_for_a_batch_is_not_taken() {
    let stream = get(|ws: WebSocketUpgrade| async move {
        ws.on_upgrade(|mut socket| async move {
            let boxes = "[],".repeat(100_000);
            let huge = format!(r#"{{"v":4,"detections":[{boxes}[]]}}"#);
            let _ = socket.send(Message::Text(huge.into())).await;
            let _ = socket.recv().await;
        })
    });
    let app = Router::new().route("/api/vision/detections/ws", stream);
    let drone = Drone {
        slot: slot(1, "drone-0001"),
        lane: Lane::Lan(Default::default(), drone_at("drone-0001", app).await, None),
    };
    let control = start(vec![drone], "/nonexistent/fleet-detections.sock".into());
    let mut client = control.detections.listen();
    let got = tokio::time::timeout(Duration::from_secs(1), client.frames.recv()).await;
    assert!(got.is_err());
}

#[test]
fn a_radio_copy_of_a_hotspot_drones_boxes_is_not_sent_twice() {
    let hub = DetectionHub::default();
    let mut client = hub.listen();
    hub.batch("drone-0001", Via::Radio, "{}");
    hub.open("drone-0001");
    hub.batch("drone-0001", Via::Radio, "{}");
    hub.batch("drone-0001", Via::Hotspot, "{}");
    assert_eq!(hub.totals()["drone-0001"], 1);
    assert!(client.frames.try_recv().is_ok() && client.frames.try_recv().is_ok());
    assert!(client.frames.try_recv().is_err());
}

#[test]
fn a_client_that_does_not_read_loses_the_oldest_and_holds_nobody_back() {
    let hub = DetectionHub::default();
    let mut slow = hub.listen();
    for n in 0..BACKLOG + 5 {
        hub.batch("drone-0001", Via::Hotspot, &n.to_string());
    }
    assert!(matches!(
        slow.frames.try_recv(),
        Err(broadcast::error::TryRecvError::Lagged(5))
    ));
    let next = slow.frames.try_recv().unwrap();
    assert_eq!(next.as_str(), r#"{"batch":5,"device_id":"drone-0001"}"#);
}
