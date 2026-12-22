//! The plugin event export client: Navigation's scan, live occupancy and
//! pose topics feed the obstacle model; its lidar status feeds sensor health;
//! the vision engine's tracker batches and subject state, which the plugin
//! host forwards onto the bus, feed the movers and the follow view.

use std::path::{Path, PathBuf};

use ados_protocol::local_socket::UnixStream;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Navigation's planar scan (body FRD).
pub const TOPIC_SCAN: &str = "plugin.navigation.scan";
/// Navigation's LiDAR link status.
pub const TOPIC_LIDAR: &str = "plugin.navigation.lidar";
/// Navigation's live-map status.
pub const TOPIC_MAP_STATUS: &str = "plugin.navigation.map_status";
/// Navigation's live occupancy tiles.
pub const TOPIC_OCCUPANCY: &str = "plugin.navigation.occupancy";
/// Navigation's pose.
pub const TOPIC_POSE: &str = "plugin.navigation.pose";
/// Navigation's active EKF source set: the GNSS-denied speed cap.
pub const TOPIC_NAV_STATE: &str = "plugin.navigation.state";
/// A camera's multi-object tracker batch (`vision.detection` v4, its JSON
/// form, each detection without its appearance embeddings): tracks with a
/// world position, and person tracks the camera's geometry ranges, become
/// movers ([`crate::obstacles::Movers`]). The plugin host forwards the
/// engine's batches onto the bus.
pub const TOPIC_DETECTION: &str = "vision.detection";
/// The designated subject's world state (`vision.subject.v1`): the
/// predictions a follow intent's view is planned over.
pub const TOPIC_SUBJECT: &str = ados_protocol::vision_subject::VISION_SUBJECT_TOPIC;

/// Topics the pilot reads.
pub const TOPICS: &[&str] = &[
    TOPIC_SCAN,
    TOPIC_LIDAR,
    TOPIC_MAP_STATUS,
    TOPIC_OCCUPANCY,
    TOPIC_POSE,
    TOPIC_NAV_STATE,
    TOPIC_DETECTION,
    TOPIC_SUBJECT,
];

/// The export socket (`ADOS_PLUGIN_HOST_DIR`-aware, like the control front).
pub fn socket_path() -> PathBuf {
    std::env::var_os("ADOS_PLUGIN_HOST_DIR")
        .map_or_else(ados_protocol::paths::plugin_events_sock, |dir| {
            PathBuf::from(dir).join(ados_protocol::paths::PLUGIN_EVENTS_SOCK)
        })
}

/// Keep a subscription alive forever, forwarding `(topic, payload)`.
pub async fn run(path: PathBuf, tx: mpsc::Sender<(String, serde_json::Value)>) {
    // The last refusal logged, so an unchanged one is not repeated each retry.
    let mut refused: Option<String> = None;
    loop {
        match session(&path, &tx, &mut refused).await {
            Ok(()) => {}
            Err(e) => tracing::debug!(error = %e, "pilot_events_disconnected"),
        }
        if tx.is_closed() {
            return;
        }
        tokio::time::sleep(ados_protocol::retry::LOCAL_SOCKET.wait()).await;
    }
}

/// The reason an acknowledgement line refuses the subscription, `None` when it
/// accepts it.
fn refusal(ack: &str) -> Option<String> {
    let ack: serde_json::Value = serde_json::from_str(ack).unwrap_or_default();
    if ack.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    Some(
        ack.get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("no acknowledgement")
            .to_owned(),
    )
}

async fn session(
    path: &Path,
    tx: &mpsc::Sender<(String, serde_json::Value)>,
    refused: &mut Option<String>,
) -> std::io::Result<()> {
    let stream = UnixStream::connect(path).await?;
    let (rd, mut wr) = stream.into_split();
    let mut req =
        serde_json::to_vec(&serde_json::json!({"v": 1, "op": "subscribe", "topics": TOPICS}))?;
    req.push(b'\n');
    wr.write_all(&req).await?;
    let mut lines = BufReader::new(rd).lines();
    // The host answers before the first event.
    let Some(ack) = lines.next_line().await? else {
        return Ok(());
    };
    if let Some(reason) = refusal(&ack) {
        if refused.as_deref() != Some(&reason) {
            tracing::warn!(%reason, "pilot_events_subscribe_refused");
            *refused = Some(reason);
        }
        return Ok(());
    }
    *refused = None;
    tracing::info!("pilot_events_subscribed");
    while let Some(line) = lines.next_line().await? {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let (Some(topic), Some(payload)) =
            (v.get("topic").and_then(|t| t.as_str()), v.get("payload"))
        else {
            continue;
        };
        if tx.send((topic.to_owned(), payload.clone())).await.is_err() {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    async fn line(conn: &mut BufReader<tokio::net::UnixStream>) -> String {
        let mut s = String::new();
        conn.read_line(&mut s).await.unwrap();
        s
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_subscription_is_retried_at_a_fixed_pace_until_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("_events.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        let task = tokio::spawn(run(path, tx));
        for _ in 0..8 {
            let at = tokio::time::Instant::now();
            let (conn, _) = listener.accept().await.unwrap();
            let mut conn = BufReader::new(conn);
            assert!(line(&mut conn).await.contains("subscribe"));
            conn.write_all(b"{\"v\":1,\"error\":\"event export at its subscriber cap\"}\n")
                .await
                .unwrap();
            assert!(at.elapsed() <= ados_protocol::retry::LOCAL_SOCKET.max_wait() * 2);
        }
        let (conn, _) = listener.accept().await.unwrap();
        let mut conn = BufReader::new(conn);
        line(&mut conn).await;
        let event = json!({"v": 1, "topic": TOPIC_POSE, "payload": {"pose": 1}});
        conn.write_all(format!("{{\"v\":1,\"ok\":true}}\n{event}\n").as_bytes())
            .await
            .unwrap();
        let (topic, payload) = rx.recv().await.unwrap();
        assert_eq!((topic.as_str(), &payload["pose"]), (TOPIC_POSE, &json!(1)));
        task.abort();
    }

    #[test]
    fn only_an_ok_line_accepts_the_subscription() {
        assert_eq!(refusal(r#"{"v":1,"ok":true}"#), None);
        assert_eq!(refusal(r#"{"v":1,"error":"cap"}"#).as_deref(), Some("cap"));
        assert!(refusal("not json").is_some());
    }
}
