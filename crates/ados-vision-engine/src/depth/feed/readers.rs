//! The sockets the feed is read off: the plugin host's event export and the
//! MAVLink broadcast. Each reader reconnects quietly while its socket is absent.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ados_protocol::framebus::mono_ns;
use ados_protocol::ipc::read_newline_line;
use ados_protocol::local_socket::UnixStream;
use tokio::io::{AsyncWriteExt, BufReader};

use super::RangeFeed;

/// Longest export line taken (a 360-bin scan is a few KiB of JSON).
const MAX_LINE: usize = 512 * 1024;

/// Pause between reconnect attempts.
const RETRY: Duration = Duration::from_secs(2);

fn now_ms() -> u64 {
    mono_ns() / 1_000_000
}

/// The export socket: `$ADOS_PLUGIN_HOST_DIR/_events.sock`, default
/// [`ados_protocol::paths::plugin_events_sock`].
pub fn default_events_socket() -> PathBuf {
    std::env::var_os("ADOS_PLUGIN_HOST_DIR")
        .map_or_else(ados_protocol::paths::plugin_events_sock, |dir| {
            PathBuf::from(dir).join(ados_protocol::paths::PLUGIN_EVENTS_SOCK)
        })
}

/// What an export reader does with each event line: the line and its arrival
/// on the engine's monotonic clock, ms.
pub type ExportSink = Arc<dyn Fn(&[u8], u64) + Send + Sync>;

async fn export_session(path: &Path, topics: &[&str], sink: &ExportSink) -> std::io::Result<()> {
    let stream = UnixStream::connect(path).await?;
    let (read, mut write) = stream.into_split();
    let mut req = serde_json::to_vec(&serde_json::json!({
        "v": 1, "op": "subscribe", "topics": topics,
    }))
    .unwrap_or_default();
    req.push(b'\n');
    write.write_all(&req).await?;
    let mut reader = BufReader::new(read);
    let ack = read_newline_line(&mut reader, MAX_LINE).await?;
    let ok = ack
        .as_deref()
        .and_then(|l| serde_json::from_slice::<serde_json::Value>(l).ok())
        .and_then(|v| v.get("ok").and_then(|o| o.as_bool()))
        .unwrap_or(false);
    if !ok {
        return Err(std::io::Error::other(
            "event export refused the subscription",
        ));
    }
    tracing::info!(path = %path.display(), ?topics, "vision_event_export_connected");
    while let Some(line) = read_newline_line(&mut reader, MAX_LINE).await? {
        sink(&line, now_ms());
    }
    Ok(())
}

/// Read `topics` off the export socket into `sink` until `cancel`,
/// reconnecting quietly while the socket is absent.
pub async fn run_export_reader(
    path: PathBuf,
    topics: Vec<&'static str>,
    sink: ExportSink,
    cancel: ados_protocol::shutdown::Shutdown,
) {
    loop {
        tokio::select! {
            r = export_session(&path, &topics, &sink) => {
                if let Err(e) = r {
                    tracing::debug!(error = %e, path = %path.display(), "vision_event_export_unavailable");
                }
            }
            _ = cancel.wait() => return,
        }
        tokio::select! {
            _ = tokio::time::sleep(RETRY) => {}
            _ = cancel.wait() => return,
        }
    }
}

async fn mavlink_session(path: &Path, feed: &RangeFeed) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(path).await?;
    tracing::info!(path = %path.display(), "depth_mavlink_feed_connected");
    while let Some(rec) = ados_protocol::mavlink_socket::read_frame(&mut stream).await? {
        feed.apply_mavlink(&rec.frame, rec.rx_mono_ns / 1_000_000);
    }
    Ok(())
}

/// Keep the attitude and the rangefinder current from the MAVLink socket
/// until `cancel`.
pub async fn run_mavlink_reader(
    path: PathBuf,
    feed: Arc<RangeFeed>,
    cancel: ados_protocol::shutdown::Shutdown,
) {
    loop {
        tokio::select! {
            r = mavlink_session(&path, &feed) => {
                if let Err(e) = r {
                    tracing::debug!(error = %e, path = %path.display(), "depth_mavlink_feed_unavailable");
                }
            }
            _ = cancel.wait() => return,
        }
        tokio::select! {
            _ = tokio::time::sleep(RETRY) => {}
            _ = cancel.wait() => return,
        }
    }
}
