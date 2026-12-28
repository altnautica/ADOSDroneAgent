use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::timeout;

use super::*;

const LIMIT: Duration = Duration::from_secs(5);

struct Bench {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
    core: mpsc::Receiver<CoreReq>,
    publish: broadcast::Sender<Arc<Vec<u8>>>,
}

/// The pilot of `drone-0002`.
async fn bench() -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pilot.sock");
    let (core_tx, core) = mpsc::channel(16);
    let (publish, _) = broadcast::channel(16);
    let shared = Shared {
        core: core_tx,
        publish: publish.clone(),
        device_id: "drone-0002".into(),
        setup: None,
    };
    let at = path.clone();
    tokio::spawn(async move { serve(&at, shared).await });
    while !path.exists() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Bench {
        _dir: dir,
        path,
        core,
        publish,
    }
}

async fn send(s: &mut UnixStream, frame: Value) {
    let (_, body) = pilot::json_to_request_body(&frame).unwrap();
    pilot::write_msg(s, &body).await.unwrap();
}

async fn next(s: &mut UnixStream) -> Value {
    let body = timeout(LIMIT, pilot::read_msg(s)).await.unwrap().unwrap();
    serde_json::to_value(pilot::peek_op(&body.unwrap()).unwrap().1).unwrap()
}

#[tokio::test]
async fn a_frame_for_another_drone_never_reaches_the_core() {
    let mut b = bench().await;
    let mut s = UnixStream::connect(&b.path).await.unwrap();
    for op in ["input", "release", "session.take", "hb", "bye", "action"] {
        send(
            &mut s,
            json!({"op": op, "src": "mc", "session": 1, "seq": 1, "t_ms": 1,
                "axes": [0.0, 1.0, 0.0, 0.0], "name": "arm", "id": "a1", "target_device": "drone-0001"}),
        )
        .await;
    }
    let refused = next(&mut s).await;
    assert_eq!(refused["op"], "action_result");
    assert_eq!(refused["id"], "a1");
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["err"], "target_mismatch");
    // Its own id, and no id at all, both reach the core; nothing before them did.
    send(
        &mut s,
        json!({"op": "hb", "src": "named", "target_device": "drone-0002"}),
    )
    .await;
    send(&mut s, json!({"op": "hb", "src": "unnamed"})).await;
    for src in ["named", "unnamed"] {
        let (req, _, reply) = timeout(LIMIT, b.core.recv()).await.unwrap().unwrap();
        assert_eq!(req, Request::Hb { src: src.into() });
        let _ = reply.send(Reply::None);
    }
}

#[tokio::test]
async fn a_subscriber_for_another_drone_gets_nothing_until_it_names_this_one() {
    let b = bench().await;
    let mut s = UnixStream::connect(&b.path).await.unwrap();
    let state = |n: u8| Arc::new(pilot::encode_op("state", &json!({ "n": n })).unwrap());
    send(
        &mut s,
        json!({"op": "subscribe", "target_device": "drone-0001"}),
    )
    .await;
    while b.publish.receiver_count() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    b.publish.send(state(1)).unwrap();
    assert!(timeout(Duration::from_millis(100), pilot::read_msg(&mut s))
        .await
        .is_err());
    send(
        &mut s,
        json!({"op": "subscribe", "target_device": "drone-0002"}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    b.publish.send(state(2)).unwrap();
    assert_eq!(next(&mut s).await["n"], 2);
}

/// A ground station that changes the link a surface's frames take closes one
/// connection while the other already carries the same `sid`. The close is not
/// a request: the core hears one surface throughout and no `bye`.
#[tokio::test]
async fn closing_one_connection_says_nothing_about_the_surface_on_the_other() {
    let mut b = bench().await;
    let mut old = UnixStream::connect(&b.path).await.unwrap();
    let mut new = UnixStream::connect(&b.path).await.unwrap();
    let hb =
        |sid: &str| json!({"op": "hb", "src": "mc", "sid": sid, "target_device": "drone-0002"});
    send(&mut old, hb("t1")).await;
    send(&mut new, hb("t1")).await;
    drop(old);
    tokio::time::sleep(Duration::from_millis(50)).await;
    send(&mut new, hb("t1")).await;
    for _ in 0..3 {
        let (req, sid, reply) = timeout(LIMIT, b.core.recv()).await.unwrap().unwrap();
        assert_eq!(req, Request::Hb { src: "mc".into() });
        assert_eq!(sid.as_deref(), Some("t1"));
        let _ = reply.send(Reply::None);
    }
    assert!(b.core.try_recv().is_err());
}
