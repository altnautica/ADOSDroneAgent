//! The router's vehicle-state socket (`state.v2`): the mission state the router
//! computes (`mission` of the snapshot) feeds the pilot's launch "when done",
//! `resume` and the `mission` of its published state.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ados_protocol::local_socket::UnixStream;
use serde_json::Value;
use tokio::io::BufReader;
use tokio::sync::mpsc;

/// The feed topic the mission state arrives under (see `Pilot::on_feed`).
pub const MISSION_TOPIC: &str = "mission";

/// The router's state socket.
pub fn socket_path() -> PathBuf {
    ados_protocol::paths::run_dir().join(ados_protocol::paths::STATE_SOCK)
}

/// The `mission` object of one snapshot, with the mirror's navigation items
/// cut down to the route (`route`: each item's `seq`, `cmd`, local `ned`,
/// and `here` for an item at latitude and longitude 0, which ArduPilot flies
/// where the vehicle is) and without the revision and upload counter.
/// `items_truncated` and `speeds` pass through. `null` when the snapshot
/// carries none.
pub fn mission_of(mut snapshot: Value) -> Value {
    let mut mission = snapshot
        .get_mut(MISSION_TOPIC)
        .map(Value::take)
        .unwrap_or(Value::Null);
    if let Some(o) = mission.as_object_mut() {
        let route: Vec<Value> = o
            .remove("items")
            .and_then(|i| match i {
                Value::Array(a) => Some(a),
                _ => None,
            })
            .unwrap_or_default()
            .into_iter()
            .map(|i| {
                let zero = |k: &str| i.get(k).and_then(Value::as_i64) == Some(0);
                // The item's height above home where its frame gives one
                // (MAV_FRAME_GLOBAL_RELATIVE_ALT(_INT)).
                let rel = matches!(i.get("frame").and_then(Value::as_u64), Some(3 | 6));
                let up_m = i.get("alt_m").filter(|_| rel).cloned();
                serde_json::json!({
                    "seq": i.get("seq").cloned().unwrap_or(Value::Null),
                    "cmd": i.get("cmd").cloned().unwrap_or(Value::Null),
                    "ned": i.get("ned").cloned().unwrap_or(Value::Null),
                    "here": zero("lat_e7") && zero("lon_e7"),
                    "up_m": up_m.unwrap_or(Value::Null),
                })
            })
            .collect();
        o.remove("rev");
        o.remove("uploads_seen");
        o.insert("route".into(), Value::Array(route));
    }
    mission
}

/// Keep a subscription alive forever, forwarding each snapshot's mission
/// state as `(MISSION_TOPIC, mission)`. While the socket is down the mission
/// state is unknown, so `null` is forwarded once per lost session.
pub async fn run(path: PathBuf, tx: mpsc::Sender<(String, Value)>) {
    let mut backoff = Duration::from_millis(500);
    loop {
        match session(&path, &tx).await {
            Ok(true) => backoff = Duration::from_millis(500),
            Ok(false) => {}
            Err(e) => tracing::debug!(error = %e, "pilot_router_state_disconnected"),
        }
        if tx.send((MISSION_TOPIC.into(), Value::Null)).await.is_err() {
            return;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(10));
    }
}

/// One connection. `Ok(true)` when at least one snapshot arrived.
async fn session(path: &Path, tx: &mpsc::Sender<(String, Value)>) -> std::io::Result<bool> {
    let stream = UnixStream::connect(path).await?;
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    let mut got = false;
    while let Some(snapshot) =
        ados_protocol::state::read_state_value_into(&mut reader, &mut buf).await?
    {
        if !got {
            tracing::info!("pilot_router_state_connected");
            got = true;
        }
        if tx
            .send((MISSION_TOPIC.into(), mission_of(snapshot)))
            .await
            .is_err()
        {
            return Ok(got);
        }
    }
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(unix)]
    use tokio::io::AsyncWriteExt;

    #[test]
    fn mission_of_keeps_the_state_and_drops_the_mirror() {
        let snap = json!({
            "armed": true,
            "mission": {"state": "active", "seq": 2, "total": 4, "item_reached": 1, "id": null,
                        "source": "mission_state", "age_ms": 80, "landing_seq": false,
                        "rev": 3, "uploads_seen": 1, "items": [{"seq": 1, "cmd": 16}]},
        });
        let m = mission_of(snap);
        assert_eq!(m["state"], "active");
        assert!(m.get("items").is_none() && m.get("rev").is_none());
        assert!(m.get("uploads_seen").is_none());
        let typed: ados_protocol::pilot::Mission = serde_json::from_value(m).unwrap();
        assert_eq!(typed.seq, Some(2));
        assert_eq!(mission_of(json!({"armed": false})), Value::Null);
    }

    #[test]
    fn the_mission_target_survives_mission_of() {
        let snap = json!({"mission": {"state": "active", "seq": 3, "total": 4,
            "item_reached": 2, "id": null, "source": "mission_state", "age_ms": 40,
            "landing_seq": false, "rev": 2, "uploads_seen": 0, "items": [],
            "target": {"seq": 3, "cmd": 18, "ned": [25.0, 15.0, -10.0], "radius_m": 30.0}}});
        let m = mission_of(snap);
        assert_eq!(m["target"]["seq"], 3);
        let typed: ados_protocol::pilot::Mission = serde_json::from_value(m).unwrap();
        let target = typed.target.expect("target");
        assert_eq!((target.seq, target.cmd), (3, 18));
        assert_eq!(target.ned, Some([25.0, 15.0, -10.0]));
        assert_eq!(target.radius_m, Some(30.0));
        // An item without a position.
        let m = mission_of(json!({"mission": {"state": "active", "seq": 2, "total": 4,
            "item_reached": 1, "id": null, "source": "mission_state", "age_ms": 40,
            "landing_seq": false, "target": {"seq": 2, "cmd": 93, "ned": null}}}));
        let typed: ados_protocol::pilot::Mission = serde_json::from_value(m).unwrap();
        let target = typed.target.expect("target");
        assert_eq!((target.cmd, target.ned, target.radius_m), (93, None, None));
    }

    #[test]
    fn a_mission_before_mission_current_parses_with_null_numbers() {
        let m = mission_of(
            json!({"mission": {"state": "none", "seq": null, "total": null,
            "item_reached": null, "id": null, "source": "fallback", "age_ms": null,
            "landing_seq": false}}),
        );
        let typed: ados_protocol::pilot::Mission = serde_json::from_value(m).unwrap();
        assert_eq!(typed.state, "none");
        assert_eq!(typed.seq, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn snapshots_from_the_state_socket_are_forwarded_then_null_on_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let task = tokio::spawn(run(path, tx));
        let (mut conn, _) = listener.accept().await.unwrap();
        let snap = json!({"mission": {"state": "complete", "seq": 4, "total": 4,
            "item_reached": 3, "id": null, "source": "mission_state", "age_ms": 10,
            "landing_seq": false, "items": []}});
        let frame = ados_protocol::state::encode_v2(&snap).unwrap();
        conn.write_all(&frame).await.unwrap();
        let (topic, m) = rx.recv().await.unwrap();
        assert_eq!(topic, MISSION_TOPIC);
        assert_eq!(m["state"], "complete");
        drop(conn);
        let (_, lost) = rx.recv().await.unwrap();
        assert_eq!(lost, Value::Null);
        task.abort();
    }
}
