//! The router's vehicle-state socket (`state.v2`): the mission state the router
//! computes (`mission` of the snapshot) feeds the pilot's launch "when done",
//! `resume` and the `mission` of its published state.

use std::path::{Path, PathBuf};

use ados_protocol::local_socket::UnixStream;
use serde_json::Value;
use tokio::io::BufReader;
use tokio::sync::mpsc;

pub mod route;
use route::{Here, Route};

/// The feed topic the mission state arrives under (see `Pilot::on_feed`).
pub const MISSION_TOPIC: &str = "mission";

/// The router's state socket.
pub fn socket_path() -> PathBuf {
    ados_protocol::paths::run_dir().join(ados_protocol::paths::STATE_SOCK)
}

/// The feed payload of one snapshot: the router's `mission` object without its
/// revision and upload counter, plus the route the mirror file holds at that
/// revision (`route`: each item's `seq`, `cmd`, local `ned`, its height above
/// home `up_m` where its frame gives one, and `here` for an item at latitude
/// and longitude 0, which ArduPilot flies where the vehicle is; with `speeds`
/// and `items_truncated`). Without that route the payload is `route_stale`.
/// `null` when the snapshot carries no mission.
pub fn mission_of(mut snapshot: Value, route: Option<&Route>) -> Value {
    let Some(Value::Object(mut mission)) = snapshot.get_mut(MISSION_TOPIC).map(Value::take) else {
        return Value::Null;
    };
    mission.remove("rev");
    mission.remove("uploads_seen");
    match route {
        Some(route) => route.fill(&mut mission, Here::of(&snapshot)),
        None => {
            mission.insert("route_stale".into(), Value::Bool(true));
        }
    }
    Value::Object(mission)
}

/// The mirror revision a snapshot names, once a mission has been mirrored.
fn rev_of(snapshot: &Value) -> Option<u64> {
    snapshot.get(MISSION_TOPIC)?.get("rev")?.as_u64()
}

/// Keep a subscription alive forever, forwarding each snapshot's mission
/// state as `(MISSION_TOPIC, mission)`. While the socket is down the mission
/// state is unknown, so `null` is forwarded once per lost session.
pub async fn run(path: PathBuf, tx: mpsc::Sender<(String, Value)>) {
    loop {
        if let Err(e) = session(&path, &tx).await {
            tracing::debug!(error = %e, "pilot_router_state_disconnected");
        }
        if tx.send((MISSION_TOPIC.into(), Value::Null)).await.is_err() {
            return;
        }
        tokio::time::sleep(ados_protocol::retry::LOCAL_SOCKET.wait()).await;
    }
}

/// One connection. The route is loaded when the published revision changes,
/// and never kept across connections: a restarted router counts again from 0.
async fn session(path: &Path, tx: &mpsc::Sender<(String, Value)>) -> std::io::Result<()> {
    let stream = UnixStream::connect(path).await?;
    let mirror = path.with_file_name(route::MIRROR_FILE);
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    let mut connected = false;
    let mut route: Option<Route> = None;
    while let Some(snapshot) =
        ados_protocol::state::read_state_value_into(&mut reader, &mut buf).await?
    {
        if !connected {
            tracing::info!("pilot_router_state_connected");
            connected = true;
        }
        let rev = rev_of(&snapshot);
        if route.as_ref().map(Route::rev) != rev {
            route = match rev {
                Some(rev) => Route::load(&mirror, rev).await,
                None => None,
            };
        }
        if tx
            .send((MISSION_TOPIC.into(), mission_of(snapshot, route.as_ref())))
            .await
            .is_err()
        {
            return Ok(());
        }
    }
    Ok(())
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
                        "rev": 3, "uploads_seen": 1},
        });
        let m = mission_of(snap, None);
        assert_eq!(m["state"], "active");
        assert_eq!(m["route_stale"], true);
        assert!(m.get("rev").is_none());
        assert!(m.get("uploads_seen").is_none());
        let typed: ados_protocol::pilot::Mission = serde_json::from_value(m).unwrap();
        assert_eq!(typed.seq, Some(2));
        assert_eq!(mission_of(json!({"armed": false}), None), Value::Null);
    }

    #[test]
    fn the_mission_target_survives_mission_of() {
        let snap = json!({"mission": {"state": "active", "seq": 3, "total": 4,
            "item_reached": 2, "id": null, "source": "mission_state", "age_ms": 40,
            "landing_seq": false, "rev": 2, "uploads_seen": 0,
            "target": {"seq": 3, "cmd": 18, "ned": [25.0, 15.0, -10.0], "radius_m": 30.0}}});
        let m = mission_of(snap, None);
        assert_eq!(m["target"]["seq"], 3);
        let typed: ados_protocol::pilot::Mission = serde_json::from_value(m).unwrap();
        let target = typed.target.expect("target");
        assert_eq!((target.seq, target.cmd), (3, 18));
        assert_eq!(target.ned, Some([25.0, 15.0, -10.0]));
        assert_eq!(target.radius_m, Some(30.0));
        // An item without a position.
        let m = mission_of(
            json!({"mission": {"state": "active", "seq": 2, "total": 4,
            "item_reached": 1, "id": null, "source": "mission_state", "age_ms": 40,
            "landing_seq": false, "target": {"seq": 2, "cmd": 93, "ned": null}}}),
            None,
        );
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
            None,
        );
        let typed: ados_protocol::pilot::Mission = serde_json::from_value(m).unwrap();
        assert_eq!(typed.state, "none");
        assert_eq!(typed.seq, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_route_follows_the_mirror_revision_then_null_on_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sock");
        let write_mirror = |rev: u32, seqs: &[u32]| {
            let items: Vec<Value> = seqs
                .iter()
                .map(|s| {
                    json!({"param1": 0.0, "param2": 0.0, "param3": 0.0, "param4": 0.0,
                           "x": 470_000_000, "y": 85_000_000, "z": 10.0, "seq": s, "command": 16,
                           "frame": 6, "current": 0, "autocontinue": 1, "mission_type": 0})
                })
                .collect();
            let body = json!({"rev": rev, "present": true, "count": items.len(),
                              "home_slot": true, "items": items});
            std::fs::write(dir.path().join(route::MIRROR_FILE), body.to_string()).unwrap();
        };
        let snap = |rev: u32| {
            let snap = json!({"mission": {"state": "complete", "seq": 4, "total": 4,
                "item_reached": 3, "id": null, "source": "mission_state", "age_ms": 10,
                "landing_seq": false, "rev": rev, "uploads_seen": 0}});
            ados_protocol::state::encode_v2(&snap).unwrap()
        };
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let task = tokio::spawn(run(path, tx));
        let (mut conn, _) = listener.accept().await.unwrap();
        let seqs = |m: &Value| -> Vec<u64> {
            let route = m["route"].as_array().expect("a route");
            route.iter().map(|i| i["seq"].as_u64().unwrap()).collect()
        };

        write_mirror(1, &[0, 1, 2]);
        conn.write_all(&snap(1)).await.unwrap();
        let (topic, m) = rx.recv().await.unwrap();
        assert_eq!(topic, MISSION_TOPIC);
        assert_eq!(m["state"], "complete");
        assert_eq!(seqs(&m), [1, 2]);
        assert!(m.get("route_stale").is_none());
        // A revision the file does not hold is never flown on the old route.
        conn.write_all(&snap(2)).await.unwrap();
        let (_, m) = rx.recv().await.unwrap();
        assert!(m.get("route").is_none());
        assert_eq!(m["route_stale"], true);
        write_mirror(2, &[0, 1, 2, 3]);
        conn.write_all(&snap(2)).await.unwrap();
        let (_, m) = rx.recv().await.unwrap();
        assert_eq!(seqs(&m), [1, 2, 3]);
        drop(conn);
        let (_, lost) = rx.recv().await.unwrap();
        assert_eq!(lost, Value::Null);
        task.abort();
    }
}
