//! One `WS /api/v1/pilot/stream` connection: JSON client frames to the pilot
//! socket, pilot messages back as JSON.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ados_protocol::local_socket::UnixStream;
use ados_protocol::pilot;
use axum::extract::ws::{Message, WebSocket};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use ados_control_core::routes::ws::{client_still_open, send_json};

/// Nothing sent for this long: send a keepalive.
const KEEPALIVE: Duration = Duration::from_secs(1);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The JSON frame a pilot message becomes, or `None` for messages a surface
/// does not see (sticks, lease events, obstacles: those reach surfaces through
/// the nav stream or the plugin host).
pub fn to_client(op: &str, body: rmpv::Value) -> Option<Value> {
    let mut v = serde_json::to_value(&body).ok()?;
    if let Some(m) = v.as_object_mut() {
        m.remove("op");
    }
    match op {
        "state" => Some(json!({"kind": "pilot", "ts_ms": now_ms(), "data": v})),
        "action_result" => {
            let mut out = json!({"kind": "action_result"});
            if let (Some(o), Some(src)) = (out.as_object_mut(), v.as_object()) {
                o.extend(src.clone());
            }
            Some(out)
        }
        _ => None,
    }
}

/// A rejected action, answered without reaching the pilot.
fn action_error(frame: &Value, err: &str) -> Option<Value> {
    (frame.get("op").and_then(Value::as_str) == Some("action")).then(|| {
        json!({"kind": "action_result", "name": frame.get("name").cloned().unwrap_or(Value::Null),
               "id": frame.get("id").cloned().unwrap_or(Value::Null), "ok": false, "err": err})
    })
}

/// A surface's JSON frame as the decoded request and the `pilot.v1` body sent
/// to the pilot, or the error a surface is answered with.
///
/// Only [`pilot::SURFACE_OPS`] pass: lease, goal, swarm, feed, view and setup
/// ops belong to on-box services, not to an operator socket. Each frame is
/// forwarded as sent, so its `sid` (the surface instance id) and its
/// `target_device` (the drone it is for) reach the pilot.
fn decode_surface_frame(frame: &Value) -> Result<(pilot::Request, Vec<u8>), &'static str> {
    let op = frame.get("op").and_then(Value::as_str).unwrap_or("");
    if !pilot::SURFACE_OPS.contains(&op) {
        return Err("unknown_op");
    }
    pilot::json_to_request_body(frame).map_err(|e| {
        tracing::info!(error = %e, op, "pilot_stream_frame_rejected");
        "malformed"
    })
}

pub(super) async fn pilot_stream_loop(mut socket: WebSocket, path: PathBuf) {
    let stream = match UnixStream::connect(&path).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "pilot_stream_no_pilot");
            let _ = send_json(
                &mut socket,
                &json!({"kind": "error", "err": "pilot_unavailable"}),
            )
            .await;
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
    };
    let (mut rd, mut wr) = stream.into_split();
    let (to_pilot, mut to_pilot_rx) = mpsc::channel::<Vec<u8>>(128);
    let (from_pilot, mut from_pilot_rx) = mpsc::channel::<Value>(128);
    let writer = tokio::spawn(async move {
        while let Some(b) = to_pilot_rx.recv().await {
            if pilot::write_msg(&mut wr, &b).await.is_err() {
                break;
            }
        }
    });
    let reader = tokio::spawn(async move {
        while let Ok(Some(body)) = pilot::read_msg(&mut rd).await {
            let Ok((op, v)) = pilot::peek_op(&body) else {
                continue;
            };
            if let Some(frame) = to_client(&op, v) {
                if from_pilot.send(frame).await.is_err() {
                    break;
                }
            }
        }
    });
    // Subscribed from the start with no drone named: a drone's own pilot, or a
    // ground station's only drone. A surface that names one subscribes again.
    let _ = to_pilot
        .send(pilot::encode_op("subscribe", &()).unwrap_or_default())
        .await;
    let mut last_sent = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                if !client_still_open(&incoming) {
                    break;
                }
                let Some(Ok(Message::Text(text))) = incoming else { continue };
                let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
                match decode_surface_frame(&frame) {
                    Ok((_, body)) => {
                        if to_pilot.send(body).await.is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        if let Some(r) = action_error(&frame, err) {
                            if !send_json(&mut socket, &r).await { break; }
                        }
                    }
                }
            }
            frame = from_pilot_rx.recv() => {
                let Some(frame) = frame else {
                    let _ = send_json(&mut socket, &json!({"kind": "error", "err": "pilot_unavailable"})).await;
                    break;
                };
                if !send_json(&mut socket, &frame).await {
                    break;
                }
                last_sent = Instant::now();
            }
            _ = tick.tick() => {
                if last_sent.elapsed() >= KEEPALIVE {
                    if !send_json(&mut socket, &json!({"kind": "keepalive", "ts_ms": now_ms()})).await {
                        break;
                    }
                    last_sent = Instant::now();
                }
            }
        }
    }
    reader.abort();
    writer.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_becomes_a_pilot_frame_and_action_results_keep_their_fields() {
        let state = rmpv::ext::to_value(json!({"op": "state", "owner": "pilot"})).unwrap();
        let f = to_client("state", state).unwrap();
        assert_eq!(f["kind"], "pilot");
        assert_eq!(f["data"]["owner"], "pilot");
        assert!(f["data"].get("op").is_none());
        let res = rmpv::ext::to_value(
            json!({"op": "action_result", "name": "take_control", "id": "x", "ok": true}),
        )
        .unwrap();
        let f = to_client("action_result", res).unwrap();
        assert_eq!(
            f,
            json!({"kind": "action_result", "name": "take_control", "id": "x", "ok": true})
        );
        assert!(to_client("sticks", rmpv::Value::Nil).is_none());
    }

    #[test]
    fn rejected_actions_are_answered() {
        let frame = json!({"op": "action", "name": "arm", "id": "1"});
        assert_eq!(
            action_error(&frame, "malformed").unwrap()["err"],
            "malformed"
        );
        assert!(action_error(&json!({"op": "input"}), "malformed").is_none());
    }

    /// The shared client-frame fixture every surface's encoder is checked
    /// against decodes, through the stream's own path, to the request it names.
    #[test]
    fn the_shared_client_frames_decode_to_their_requests() {
        let doc: Value = serde_json::from_str(include_str!(
            "../../../../ados-control/tests/fixtures/pilot-requests.json"
        ))
        .unwrap();
        let decode = |key: &str| {
            let (req, body) =
                decode_surface_frame(&doc[key]).unwrap_or_else(|e| panic!("{key} refused: {e}"));
            assert_eq!(pilot::decode_request(&body).unwrap(), req, "{key} body");
            req
        };
        assert_eq!(
            decode("input"),
            pilot::Request::Input(pilot::Input {
                src: "android".into(),
                session: 7,
                seq: 12,
                t_ms: 3400,
                axes: [0.25, -1.0, 0.0, 0.5],
                buttons: 65537,
            })
        );
        assert_eq!(
            decode("release"),
            pilot::Request::Release {
                src: "android".into(),
                session: 7
            }
        );
        assert_eq!(
            decode("session_take"),
            pilot::Request::SessionTake {
                src: "android".into(),
                session: 8
            }
        );
        assert_eq!(
            decode("hb"),
            pilot::Request::Hb {
                src: "android".into()
            }
        );
        assert_eq!(
            decode("bye"),
            pilot::Request::Bye {
                src: "android".into()
            }
        );
        assert_eq!(
            decode("action"),
            pilot::Request::Action(pilot::ActionReq {
                name: "hand_to_fc".into(),
                src: "android".into(),
                args: Some(json!({"mode": "loiter"})),
                id: Some("3".into()),
            })
        );
        assert_eq!(
            decode("goto"),
            pilot::Request::Action(pilot::ActionReq {
                name: "goto".into(),
                src: "android".into(),
                args: Some(json!({"lat": 12.9716, "lon": 77.5946, "alt_m": 25.5})),
                id: Some("4".into()),
            })
        );
        assert_eq!(doc.as_object().unwrap().len(), 7, "every entry is checked");
        for (key, frame) in doc.as_object().unwrap() {
            let (_, body) = decode_surface_frame(frame).unwrap();
            assert_eq!(
                pilot::surface_sid(&body).as_deref(),
                Some("0f1e2d3c4b5a69788796a5b4c3d2e1f0"),
                "{key} keeps its instance id"
            );
        }
    }

    #[test]
    fn frames_outside_the_surface_ops_are_refused() {
        let frame = json!({"op": "lease.acquire", "holder": {"plugin_id": "p", "skill_id": "s"}});
        assert_eq!(decode_surface_frame(&frame).unwrap_err(), "unknown_op");
        let frame = json!({"op": "input", "src": "mc"});
        assert_eq!(decode_surface_frame(&frame).unwrap_err(), "malformed");
    }

    #[test]
    fn a_target_passes_through_and_a_bad_one_is_refused() {
        let frame =
            json!({"op": "subscribe", "src": "mc", "sid": "t1", "target_device": "drone-0007"});
        let (req, body) = decode_surface_frame(&frame).unwrap();
        assert_eq!(req, pilot::Request::Subscribe);
        let sent = pilot::decode_client(&body).unwrap();
        assert_eq!(sent.target_device.as_deref(), Some("drone-0007"));
        for bad in [json!(0), json!(255), json!("7")] {
            let frame = json!({"op": "action", "name": "arm", "src": "mc", "target": bad});
            assert_eq!(decode_surface_frame(&frame).unwrap_err(), "malformed");
        }
    }

    /// Prints, for every shared client frame, the JSON a surface sends and the
    /// `pilot.v1` body this stream sends the pilot for it; and, for three
    /// `state` bodies, the client frame's `data`. Another ground
    /// implementation that carries these frames over the radio asserts the same
    /// bytes. Run with `cargo test -p ados-control-flight ground_vectors -- --nocapture`.
    #[test]
    fn ground_vectors_pilot() {
        let doc: Value = serde_json::from_str(include_str!(
            "../../../../ados-control/tests/fixtures/pilot-requests.json"
        ))
        .unwrap();
        for (key, frame) in doc.as_object().unwrap() {
            let (_, body) = decode_surface_frame(frame).unwrap();
            println!("PILOTJSON {key} {}", serde_json::to_string(frame).unwrap());
            println!("VECTOR pilot_{key} {}", hex::encode(&body));
        }
        let fixture: ados_protocol::pilot::PilotState = serde_json::from_str(include_str!(
            "../../../../ados-control/tests/fixtures/pilot-frame.json"
        ))
        .unwrap();
        let states = [
            ("full", pilot::encode_op("state", &fixture).unwrap()),
            ("minimal", pilot::encode_op("state", &json!({"owner": "pilot"})).unwrap()),
            (
                "mixed",
                pilot::encode_op(
                    "state",
                    &json!({"owner": "operator", "fc_mode": -3, "input_age_ms": 70000,
                            "min_clearance_m": -0.5, "big": 5_000_000_000u64, "flags": [true, false, null],
                            "label": "x".repeat(40)}),
                )
                .unwrap(),
            ),
        ];
        for (name, body) in states {
            let (op, v) = pilot::peek_op(&body).unwrap();
            let client = to_client(&op, v).unwrap();
            println!("VECTOR state_{name} {}", hex::encode(&body));
            println!("STATEJSON {name} {}", client["data"]);
        }
    }
}
