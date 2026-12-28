use super::*;
use tokio::net::UnixListener;

/// A one-connection-at-a-time fake supervisor: answers each request line
/// with the reply `answer` computes, after `delay` for `start_bind`.
fn fake_supervisor(
    dir: &Path,
    delay: Duration,
    answer: fn(&Value) -> Option<Value>,
) -> std::path::PathBuf {
    let path = dir.join("supervisor.sock");
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        let cancelled = std::sync::Arc::new(tokio::sync::Notify::new());
        loop {
            let Ok((conn, _)) = listener.accept().await else {
                return;
            };
            let cancelled = cancelled.clone();
            tokio::spawn(async move {
                let mut conn = BufReader::new(conn);
                let mut line = String::new();
                if conn.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                if req["op"] == "cancel_bind" {
                    cancelled.notify_waiters();
                }
                if req["op"] == "start_bind" {
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = cancelled.notified() => {}
                    }
                }
                if let Some(reply) = answer(&req) {
                    let mut out = serde_json::to_vec(&reply).unwrap();
                    out.push(b'\n');
                    let _ = conn.get_mut().write_all(&out).await;
                }
            });
        }
    });
    path
}

fn session_reply(req: &Value) -> Option<Value> {
    Some(match req["op"].as_str() {
        Some("start_bind") => {
            json!({"ok": true, "session": {"state": "done", "role": req["role"]}})
        }
        Some("bind_status") => json!({"ok": true, "session": {"state": "aborted"}}),
        _ => json!({"ok": true}),
    })
}

#[tokio::test]
async fn a_completed_bind_returns_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let sock = fake_supervisor(dir.path(), Duration::ZERO, session_reply);
    let session = start_bind(
        &sock,
        &json!({"op": "start_bind", "role": "gs"}),
        LOCAL_BIND_CAP,
    )
    .await
    .unwrap();
    assert_eq!(session, json!({"state": "done", "role": "gs"}));
}

#[tokio::test]
async fn the_cap_cancels_the_session_and_returns_its_terminal_state() {
    let dir = tempfile::tempdir().unwrap();
    let sock = fake_supervisor(dir.path(), Duration::from_secs(60), session_reply);
    let session = start_bind(
        &sock,
        &json!({"op": "start_bind", "role": "drone"}),
        Duration::from_millis(200),
    )
    .await
    .unwrap();
    // The cancel released the rendezvous, which then answered the original
    // connection with its terminal session.
    assert_eq!(session["role"], json!("drone"));
}

#[tokio::test]
async fn cancel_releases_the_waiting_bind_and_an_absent_socket_fails() {
    let dir = tempfile::tempdir().unwrap();
    let sock = fake_supervisor(dir.path(), Duration::from_secs(60), session_reply);
    let waiting = {
        let sock = sock.clone();
        tokio::spawn(async move {
            start_bind(
                &sock,
                &json!({"op": "start_bind", "role": "gs"}),
                LOCAL_BIND_CAP,
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(cancel_bind(&sock).await, Ok(()));
    // The operator's cancel, not the 300 s cap, ends the rendezvous.
    let session = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the cancel released the bind")
        .unwrap()
        .unwrap();
    assert_eq!(session["role"], json!("gs"));
    assert_eq!(cancel_bind(&dir.path().join("absent.sock")).await, Err(()));
}

#[tokio::test]
async fn a_busy_supervisor_is_a_busy_failure_and_an_absent_one_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let sock = fake_supervisor(dir.path(), Duration::ZERO, |_| {
        Some(json!({"ok": false, "error": "E_BIND_IN_PROGRESS"}))
    });
    assert_eq!(
        start_bind(&sock, &json!({"op": "start_bind"}), LOCAL_BIND_CAP).await,
        Err(BindFailure::Busy)
    );
    let absent = dir.path().join("absent.sock");
    assert_eq!(
        start_bind(&absent, &json!({"op": "start_bind"}), LOCAL_BIND_CAP).await,
        Err(BindFailure::Unavailable)
    );
    assert_eq!(bind_status(&absent).await, json!({}));
}

#[test]
fn unpair_removes_the_keys_and_disarms_auto_pair() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("wfb");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("tx.key"), [1u8; 64]).unwrap();
    std::fs::write(keys.join("rx.key"), [2u8; 64]).unwrap();
    let secret = dir.path().join("relay-peer-secret");
    std::fs::write(&secret, b"s").unwrap();
    let cfg = dir.path().join("config.yaml");
    std::fs::write(
        &cfg,
        "agent:\n  name: gs\nvideo:\n  wfb:\n    channel: 149\n    paired_with_device_id: d1\n    paired_at: '2026-01-01'\n    auto_pair_enabled: true\nground_station:\n  paired_drone_id: d1\n  paired_at: '2026-01-01'\n",
    )
    .unwrap();

    unpair_at(&cfg, &keys, &secret, "gs").unwrap();

    assert!(!keys.join("tx.key").exists() && !keys.join("rx.key").exists());
    assert!(!secret.exists());
    let doc: serde_norway::Value =
        serde_norway::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    let wfb = &doc["video"]["wfb"];
    assert!(wfb.get("paired_with_device_id").is_none());
    assert!(wfb.get("paired_at").is_none());
    assert_eq!(wfb["auto_pair_enabled"], serde_norway::Value::Bool(false));
    assert_eq!(wfb["channel"].as_i64(), Some(149));
    assert!(doc["ground_station"].get("paired_drone_id").is_none());
    assert_eq!(doc["agent"]["name"].as_str(), Some("gs"));
}
