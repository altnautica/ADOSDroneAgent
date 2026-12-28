//! The vehicle-state socket reader.
//!
//! The MAVLink service owns `/run/ados/state.sock` and pushes the last-known
//! snapshot on connect, then a fresh one at ~10 Hz. This client connects, decodes
//! each frame, and holds the latest snapshot behind a shared lock so the status
//! and telemetry routes read it without blocking. The frame is self-describing,
//! so the same reader decodes either wire format no matter which the producer is
//! currently emitting:
//!
//! - **v1**: a newline-terminated JSON object, whose first byte is always `{`
//!   (`0x7B`).
//! - **v2**: a 4-byte big-endian length prefix + msgpack body. A snapshot is far
//!   smaller than 16 MB, so the most-significant length byte (the first byte on
//!   the wire) is always `0x00`.
//!
//! Sniffing that first byte means the encoder flag can be flipped across a
//! deployment without lock-stepping every consumer restart.
//!
//! The socket is absent on a host with no agent, and on an idle or unpaired agent
//! before the state hub comes up. That is normal, not an error: the reader logs
//! the absence at debug level, retries on a backoff, and the snapshot stays
//! `None` so the routes degrade (an empty status, an empty telemetry) rather than
//! fail. The client only ever reads; the state wire model stays frozen.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_protocol::local_socket::UnixStream;
use ados_protocol::retry::RetryPace;
use ados_protocol::state::read_state_value_into;
use parking_lot::Mutex;
use serde_json::Value;
use tokio::io::BufReader;
use tokio::sync::oneshot;

/// The MAVLink service's state socket under the run directory, so a test
/// points it at a tempdir and a dev rig can move the whole run tree.
pub fn default_state_socket() -> PathBuf {
    ados_protocol::paths::state_sock()
}

/// Reconnect pacing.
///
/// This was a 250 ms ladder doubling to a 5 s ceiling. On a *local Unix
/// socket* that growth buys nothing and costs the only thing that matters:
/// there is one reader per socket, so there is no herd to spread, and the
/// socket reappearing is the common case (the state hub restarted). The ladder
/// meant the reader sat idle for up to five seconds after the peer was already
/// back, with `/api/status/full` and `/api/telemetry` serving a stale snapshot
/// for that whole window. Fixed and short instead — see
/// [`ados_protocol::retry`] for why no recovery loop in this tree grows or
/// gives up.
const RECONNECT_PACE: RetryPace = ados_protocol::retry::LOCAL_SOCKET;

/// How old the held snapshot may be before readers treat it as absent. The
/// producer publishes at ~10 Hz whether or not an FC is attached, so a snapshot
/// older than this means the state hub stopped (crashed, restarting, or wedged)
/// and its last armed/mode/battery values are no longer the vehicle's.
pub const STATE_STALE_AFTER: Duration = Duration::from_secs(3);

/// How long one frame may take to arrive before the stream is treated as dead.
/// A producer that holds the socket open but stops writing would otherwise
/// leave the reader blocked for ever while the snapshot goes stale; past this
/// the stream ends and the fixed reconnect pace re-dials.
const FRAME_IDLE_TIMEOUT: Duration = STATE_STALE_AFTER.saturating_add(Duration::from_secs(1));

/// The shared, latest vehicle-state snapshot and when it arrived. `None` until
/// the first frame decodes. A route reads it through [`StateIpcClient::snapshot`],
/// which drops a snapshot older than [`STATE_STALE_AFTER`].
type Snapshot = Arc<Mutex<Option<(Instant, Value)>>>;

/// Reads the state socket and holds the latest snapshot.
///
/// Cheap to clone (the snapshot is an `Arc`); the route surface holds one in the
/// app state and the background reader task holds another. Build it with
/// [`StateIpcClient::spawn`], which starts the connect-and-read loop; drop the
/// returned client (or call `StateIpcClient::shutdown`) to stop the task.
#[derive(Clone)]
pub struct StateIpcClient {
    snapshot: Snapshot,
}

/// A handle that stops the reader task on shutdown and joins it. The daemon holds
/// this for the lifetime of the run; the route surface holds only the cloned
/// [`StateIpcClient`].
pub struct StateIpcHandle {
    stop: Option<oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<()>,
}

impl StateIpcHandle {
    /// Signal the reader to stop and wait for it to wind down.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        // A panicked reader must not be swallowed here: under the release
        // profile's `panic = "abort"` it already killed the process, so tests
        // re-raise it to see the same failure.
        if let Err(e) = self.join.await {
            if e.is_panic() {
                std::panic::resume_unwind(e.into_panic());
            }
        }
    }
}

impl StateIpcClient {
    /// Build a client with an empty snapshot and no reader. Used where the
    /// snapshot is fed by a test, or before [`StateIpcClient::spawn`] starts the
    /// loop. A route reading this returns the empty-degraded shape.
    pub fn disconnected() -> Self {
        Self {
            snapshot: Arc::new(Mutex::new(None)),
        }
    }

    /// Spawn the background reader against the given socket path and return the
    /// client paired with its stop handle. The reader connects, decodes snapshots
    /// into the shared cell, and reconnects with backoff on EOF or an absent
    /// socket until the handle is shut down.
    pub fn spawn(socket_path: PathBuf) -> (Self, StateIpcHandle) {
        let snapshot: Snapshot = Arc::new(Mutex::new(None));
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let reader_snapshot = Arc::clone(&snapshot);
        let join = tokio::spawn(read_loop(socket_path, reader_snapshot, stop_rx));
        (
            Self { snapshot },
            StateIpcHandle {
                stop: Some(stop_tx),
                join,
            },
        )
    }

    /// The latest snapshot, cloned. `None` until the first frame decodes and
    /// whenever the newest frame is older than [`STATE_STALE_AFTER`]; a route
    /// maps that to its empty-degraded shape rather than serving the last
    /// values of a state hub that has stopped publishing.
    pub fn snapshot(&self) -> Option<Value> {
        let held = self.snapshot.lock();
        match held.as_ref() {
            Some((at, value)) if at.elapsed() <= STATE_STALE_AFTER => Some(value.clone()),
            _ => None,
        }
    }

    /// `read` over the latest snapshot, without a copy of it; `None` where
    /// [`Self::snapshot`] answers none. The reader task waits meanwhile.
    pub fn with_snapshot<T>(&self, read: impl FnOnce(&Value) -> T) -> Option<T> {
        let held = self.snapshot.lock();
        match held.as_ref() {
            Some((at, value)) if at.elapsed() <= STATE_STALE_AFTER => Some(read(value)),
            _ => None,
        }
    }

    /// The latest snapshot with the instant it arrived, under the same
    /// [`STATE_STALE_AFTER`] gate as [`Self::snapshot`]. A periodic reader
    /// compares the instant with the one it last saw to tell a fresh frame from
    /// the one it already consumed.
    pub fn snapshot_at(&self) -> Option<(Instant, Value)> {
        let held = self.snapshot.lock();
        match held.as_ref() {
            Some((at, value)) if at.elapsed() <= STATE_STALE_AFTER => Some((*at, value.clone())),
            _ => None,
        }
    }

    /// Overwrite the held snapshot directly. Test-only seam: a test can prime the
    /// cell without a live socket. Not used on the production read path.
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_snapshot_for_test(&self, value: Value) {
        *self.snapshot.lock() = Some((Instant::now(), value));
    }

    /// Prime the cell with a snapshot that arrived `age` ago (test-only).
    #[cfg(any(test, feature = "test-util"))]
    pub fn set_aged_snapshot_for_test(&self, value: Value, age: Duration) {
        let at = Instant::now()
            .checked_sub(age)
            .expect("age within the monotonic clock");
        *self.snapshot.lock() = Some((at, value));
    }
}

/// Connect-then-read-then-reconnect loop, run on the background task until the
/// stop signal fires. A missing socket backs off and retries; a connected stream
/// is read frame-by-frame into the shared snapshot; an EOF or read error drops
/// back to the reconnect path.
async fn read_loop(socket_path: PathBuf, snapshot: Snapshot, stop: oneshot::Receiver<()>) {
    tokio::pin!(stop);
    // No mutable pacing state: the interval after the hundredth failure is the
    // interval after the first, which is the contract.
    tracing::info!(path = %socket_path.display(), "state client started");
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => {
                tracing::info!("state client stopping");
                return;
            }
            connected = UnixStream::connect(&socket_path) => {
                match connected {
                    Ok(stream) => {
                        tracing::debug!(path = %socket_path.display(), "state socket connected");
                        if process_stream(BufReader::new(stream), &snapshot, &mut stop).await
                            == StreamEnd::Stopped
                        {
                            // The stop signal already resolved inside the read; polling
                            // a completed oneshot again panics, so return here.
                            tracing::info!("state client stopping");
                            return;
                        }
                        // The stream ended (EOF or error). Pace the reconnect so a
                        // peer that accepts and closes at once cannot spin this loop.
                        tokio::select! {
                            _ = &mut stop => return,
                            _ = tokio::time::sleep(RECONNECT_PACE.wait()) => {}
                        }
                    }
                    Err(e) => {
                        tracing::debug!(
                            path = %socket_path.display(),
                            error = %e,
                            "state socket absent; will retry"
                        );
                        let wait = RECONNECT_PACE.wait();
                        tokio::select! {
                            _ = &mut stop => return,
                            _ = tokio::time::sleep(wait) => {}
                        }
                    }
                }
            }
        }
    }
}

/// Why [`process_stream`] returned: the stream ended on its own, or the stop
/// signal fired (and is therefore consumed and must not be polled again).
#[derive(Debug, PartialEq, Eq)]
enum StreamEnd {
    Ended,
    Stopped,
}

/// Read frames from one connected stream until EOF, a read error, a frame that
/// does not arrive within [`FRAME_IDLE_TIMEOUT`], or shutdown, updating the
/// shared snapshot on each decoded frame. One buffer is reused for every frame.
/// The seam is injectable: `reader` is any async byte source, so a test feeds
/// canned frames without a live socket.
async fn process_stream<R>(
    mut reader: R,
    snapshot: &Snapshot,
    stop: &mut std::pin::Pin<&mut oneshot::Receiver<()>>,
) -> StreamEnd
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buf = Vec::new();
    loop {
        let frame = tokio::select! {
            biased;
            _ = &mut **stop => return StreamEnd::Stopped,
            r = tokio::time::timeout(
                FRAME_IDLE_TIMEOUT,
                read_state_value_into(&mut reader, &mut buf),
            ) => r,
        };
        match frame {
            Ok(Ok(Some(value))) => {
                *snapshot.lock() = Some((Instant::now(), value));
            }
            Err(_) => {
                tracing::warn!(
                    idle_s = FRAME_IDLE_TIMEOUT.as_secs(),
                    "state stream idle; reconnecting"
                );
                return StreamEnd::Ended;
            }
            Ok(Ok(None)) | Ok(Err(_)) => return StreamEnd::Ended,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use ados_protocol::state::{encode_v1, encode_v2};
    use serde_json::json;
    use std::io::Cursor;

    fn sample() -> Value {
        json!({
            "armed": true,
            "mode": "GUIDED",
            "battery": {"voltage": 16.4, "remaining": 87},
            "fc_connected": true,
            "service_uptime": 99.0,
        })
    }

    /// Drive `process_stream` against an in-memory byte source and return the
    /// final held snapshot.
    async fn run_against(bytes: Vec<u8>) -> Option<Value> {
        let snapshot: Snapshot = Arc::new(Mutex::new(None));
        let (_tx, rx) = oneshot::channel::<()>();
        tokio::pin!(rx);
        let reader = Cursor::new(bytes);
        process_stream(reader, &snapshot, &mut rx.as_mut()).await;
        let held = snapshot.lock().clone();
        held.map(|(_, value)| value)
    }

    #[test]
    fn a_snapshot_older_than_the_stale_window_reads_as_absent() {
        // The producer publishes at ~10 Hz; a snapshot that stopped arriving is a
        // stopped state hub, and its last armed/mode values must not be served.
        let client = StateIpcClient::disconnected();
        client.set_aged_snapshot_for_test(sample(), STATE_STALE_AFTER + Duration::from_secs(1));
        assert!(client.snapshot().is_none());
        client.set_aged_snapshot_for_test(sample(), Duration::from_millis(100));
        assert_eq!(client.snapshot(), Some(sample()));
    }

    #[tokio::test]
    async fn decodes_a_v1_newline_json_frame() {
        let wire = encode_v1(&sample()).unwrap();
        let got = run_against(wire).await.expect("a snapshot decoded");
        assert_eq!(got, sample());
    }

    #[tokio::test]
    async fn decodes_a_v2_msgpack_frame() {
        let wire = encode_v2(&sample()).unwrap();
        // The v2 frame's leading length byte is 0x00 for a small snapshot.
        assert_eq!(wire[0], 0x00, "small v2 frame must lead with 0x00");
        let got = run_against(wire).await.expect("a snapshot decoded");
        assert_eq!(got, sample());
    }

    #[tokio::test]
    async fn holds_the_latest_of_two_v1_frames() {
        let mut wire = encode_v1(&json!({"mode": "STABILIZE"})).unwrap();
        wire.extend(encode_v1(&json!({"mode": "GUIDED"})).unwrap());
        let got = run_against(wire).await.expect("a snapshot decoded");
        assert_eq!(got["mode"], json!("GUIDED"));
    }

    #[tokio::test]
    async fn a_malformed_v1_line_is_skipped_then_a_good_one_lands() {
        let mut wire = b"{ not json }\n".to_vec();
        wire.extend(encode_v1(&sample()).unwrap());
        let got = run_against(wire).await.expect("the good frame decoded");
        assert_eq!(got, sample());
    }

    #[tokio::test]
    async fn no_frames_leaves_the_snapshot_none() {
        assert!(run_against(Vec::new()).await.is_none());
    }

    #[tokio::test]
    async fn disconnected_client_reads_none() {
        let client = StateIpcClient::disconnected();
        assert!(client.snapshot().is_none());
    }

    #[tokio::test]
    async fn set_snapshot_for_test_is_visible_to_readers() {
        let client = StateIpcClient::disconnected();
        client.set_snapshot_for_test(sample());
        assert_eq!(client.snapshot(), Some(sample()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_reads_a_live_socket_then_stops_on_shutdown() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sock");
        let listener = UnixListener::bind(&path).unwrap();

        let (client, handle) = StateIpcClient::spawn(path.clone());

        // Accept the client's connection and push one snapshot.
        let (mut server, _addr) = listener.accept().await.unwrap();
        let wire = encode_v1(&sample()).unwrap();
        server.write_all(&wire).await.unwrap();
        server.flush().await.unwrap();

        // The reader picks it up within the bound.
        let mut seen = None;
        for _ in 0..50 {
            if let Some(v) = client.snapshot() {
                seen = Some(v);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(seen, Some(sample()));

        handle.shutdown().await;
    }

    #[tokio::test]
    async fn spawn_against_an_absent_socket_holds_none_then_stops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.sock");
        let (client, handle) = StateIpcClient::spawn(path);
        tokio::time::sleep(Duration::from_millis(60)).await;
        // No socket → no snapshot, and no panic.
        assert!(client.snapshot().is_none());
        handle.shutdown().await;
    }

    /// One frame, then a held-open silent socket: the stream ends within the
    /// idle bound so the reconnect loop re-dials.
    #[tokio::test(start_paused = true)]
    async fn a_stalled_stream_ends_within_the_idle_bound() {
        let (reader, mut writer) = tokio::io::duplex(4096);
        tokio::io::AsyncWriteExt::write_all(&mut writer, &encode_v2(&sample()).unwrap())
            .await
            .unwrap();
        let snapshot: Snapshot = Arc::new(Mutex::new(None));
        let (_tx, rx) = oneshot::channel::<()>();
        tokio::pin!(rx);
        let started = tokio::time::Instant::now();
        let end = process_stream(reader, &snapshot, &mut rx.as_mut()).await;
        assert_eq!(end, StreamEnd::Ended);
        let waited = started.elapsed();
        assert!(
            waited >= FRAME_IDLE_TIMEOUT && waited <= Duration::from_millis(4100),
            "ended after {waited:?}"
        );
        assert_eq!(snapshot.lock().clone().map(|(_, v)| v), Some(sample()));
        drop(writer);
    }

    #[test]
    fn default_state_socket_honours_the_run_dir_override() {
        // The default path is under the resolved run dir. (Env mutation is
        // process-global; this asserts the join shape, not a specific env.)
        let p = default_state_socket();
        assert!(p.ends_with("state.sock"));
    }
}
