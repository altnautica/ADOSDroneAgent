//! The state-stream tap.
//!
//! Connects to the vehicle-state socket, reads the vehicle-state snapshot stream
//! (v1 newline JSON or v2 length-prefixed msgpack, auto-detected per frame by the
//! shared state reader), and turns each snapshot into durable rows on the same
//! ingest channel the socket producers and the hardware collector feed:
//!
//! - The scalar telemetry of interest (attitude, altitude, speed, battery, GPS,
//!   link) becomes one [`TelemetryFrame`] per dotted metric key, so the full
//!   sample cadence is recorded rather than the one-sample-per-heartbeat the
//!   ground side otherwise sees.
//! - An arm/disarm transition emits an [`EventFrame`] carrying `reason=arm` /
//!   `reason=disarm` in its detail, which the writer reads to open and close the
//!   flight session. A mode change emits a `mode.change` event.
//!
//! Connection management and snapshot processing are split so the parsing path
//! is testable without a live socket: [`process_stream`] consumes any async byte
//! source (a fixture file, a socket half, an in-memory pipe) and a test feeds it
//! synthetic snapshots from a tempdir. [`run_state_tap`] wraps it with the
//! connect-then-reconnect loop the daemon spawns.
//!
//! The socket is absent on a host with no agent, and on an idle or unpaired
//! agent before the state hub comes up. That is normal, not an error: the tap
//! logs the absence at debug level and retries at the fixed local-socket pace. It only ever reads;
//! the state wire model stays frozen.

use std::path::Path;
use std::time::{Duration, Instant};

use ados_protocol::local_socket::UnixStream;
use serde_json::Value;
use tokio::io::{AsyncRead, BufReader};
use tokio::sync::mpsc;

use ados_protocol::logd::{EventFrame, IngestFrame, Level, TelemetryFrame};
use ados_protocol::state::read_state_value;

use super::{Shutdown, SOURCE_STATE};
use crate::writer::now_us;
use ados_protocol::retry::LOCAL_SOCKET;

/// One numeric metric to lift out of a state snapshot: the dotted JSON path to
/// the value and the dotted metric key it is stored under.
struct MetricMap {
    /// Dotted path into the snapshot (`battery.voltage`, `link.rssi_dbm`, ...).
    path: &'static str,
    /// The metric key the value is recorded under.
    key: &'static str,
}

/// The numeric telemetry read from each snapshot, at the paths the MAVLink
/// router actually publishes (`VehicleState::to_wire`). Only the paths present
/// in a given snapshot are emitted; an absent or `null` field produces no row.
/// Link quality is not on this snapshot: the radio sidecar tap records it.
const METRICS: &[MetricMap] = &[
    MetricMap {
        path: "attitude.roll",
        key: "attitude.roll",
    },
    MetricMap {
        path: "attitude.pitch",
        key: "attitude.pitch",
    },
    MetricMap {
        path: "attitude.yaw",
        key: "attitude.yaw",
    },
    MetricMap {
        path: "position.alt_rel",
        key: "altitude.rel_m",
    },
    MetricMap {
        path: "position.alt_msl",
        key: "altitude.msl_m",
    },
    MetricMap {
        path: "velocity.groundspeed",
        key: "groundspeed.ms",
    },
    MetricMap {
        path: "velocity.airspeed",
        key: "airspeed.ms",
    },
    MetricMap {
        path: "battery.voltage",
        key: "battery.voltage.v",
    },
    MetricMap {
        path: "battery.current",
        key: "battery.current.a",
    },
    MetricMap {
        path: "battery.remaining",
        key: "battery.remaining.pct",
    },
    MetricMap {
        path: "gps.fix_type",
        key: "gps.fix",
    },
    MetricMap {
        path: "gps.satellites",
        key: "gps.sats",
    },
    MetricMap {
        path: "position.lat",
        key: "gps.lat",
    },
    MetricMap {
        path: "position.lon",
        key: "gps.lon",
    },
];

/// The oldest position fix recorded as a reading. The router keeps the last one
/// it decoded, so its value alone does not say it is current.
const MAX_POSITION_AGE_MS: u64 = 5_000;

/// What the previous snapshot carried, so successive snapshots can be compared
/// for arm/disarm and mode transitions. `None` before the first snapshot.
#[derive(Debug, Default)]
struct PrevState {
    armed: Option<bool>,
    mode: Option<String>,
    /// How often the numeric metrics are sampled out of the snapshot stream.
    /// `ZERO` means every snapshot is sampled.
    metric_interval: Duration,
    /// When the next metric sample is due. `None` until the first snapshot, so
    /// a freshly connected tap always records one immediately.
    next_metric_sample: Option<Instant>,
}

impl PrevState {
    /// State for a tap sampling metrics at `sample_hz`.
    fn new(sample_hz: f64) -> Self {
        Self {
            metric_interval: sample_interval(sample_hz),
            ..Self::default()
        }
    }

    /// Whether this snapshot's metrics are due, advancing the schedule when they
    /// are. Transitions never consult this — only the numeric rows are sampled.
    ///
    /// The schedule advances from *now* rather than from the previous due time,
    /// so a tap that reconnects after a gap records one sample and then resumes
    /// its cadence, instead of firing a burst to "catch up" on samples whose
    /// data no longer exists.
    fn metrics_due(&mut self, now: Instant) -> bool {
        match self.next_metric_sample {
            Some(due) if now < due => false,
            _ => {
                self.next_metric_sample = Some(now + self.metric_interval);
                true
            }
        }
    }
}

/// Default metric sample rate for the state stream: one sample per second.
///
/// The state hub publishes at roughly 10 Hz and every snapshot carries ~17
/// numeric fields, so recording all of them was ~170 rows a second — around 15
/// million rows a day — landing on flash. Nothing consumes that resolution:
/// the store's own rollups are minute- and hour-grained, so one sample per
/// second is already 60 per bucket. The raw-frame tap beside this one samples at
/// the same rate for the same reason.
///
/// This is the durable trend store, not the flight recorder of record — the
/// autopilot's own log and the router's `.tlog` hold the full-rate truth.
/// Transitions (arm, disarm, mode change) are never sampled: they drive the
/// flight-session bookkeeping and every one is recorded.
pub const DEFAULT_SAMPLE_HZ: f64 = 1.0;

/// The sampling period for a rate, clamping a non-positive or non-finite rate to
/// the default so a misconfiguration cannot silently disable sampling or divide
/// by zero. A rate of zero would mean "never", which is never what was meant.
fn sample_interval(sample_hz: f64) -> Duration {
    let hz = if sample_hz.is_finite() && sample_hz > 0.0 {
        sample_hz
    } else {
        DEFAULT_SAMPLE_HZ
    };
    Duration::from_secs_f64(1.0 / hz)
}

/// Run the state tap until `shutdown` resolves.
///
/// Connects to `socket_path`, processes the snapshot stream, and on any
/// disconnect or an absent socket reconnects at the fixed local-socket pace. A missing
/// socket is expected (no agent on a host, an idle agent before the state hub is
/// up) and is logged at debug level, never as an error.
pub async fn run_state_tap(
    socket_path: impl AsRef<Path>,
    tx: mpsc::Sender<IngestFrame>,
    sample_hz: f64,
    mut shutdown: Shutdown,
) {
    let socket_path = socket_path.as_ref();
    tracing::info!(path = %socket_path.display(), sample_hz, "state tap started");
    // Kept across reconnects: a router restart in flight is not a second arm.
    let mut prev = PrevState::new(sample_hz);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.recv() => {
                tracing::info!("state tap stopping");
                return;
            }
            connected = connect(socket_path) => {
                match connected {
                    Some(stream) => {
                        let reader = BufReader::new(stream);
                        process_stream(reader, &tx, &mut prev, &mut shutdown).await;
                        // The stream ended (EOF or a read error). Loop to
                        // reconnect; the writer side staying open is checked in
                        // process_stream, which returns on a closed channel.
                        if tx.is_closed() {
                            return;
                        }
                    }
                    None => {
                        // Absent socket: normal on a host or an idle agent.
                        let wait = LOCAL_SOCKET.wait();
                        tokio::select! {
                            _ = shutdown.recv() => {
                                tracing::info!("state tap stopping");
                                return;
                            }
                            _ = tokio::time::sleep(wait) => {}
                        }
                    }
                }
            }
        }
    }
}

/// Try once to connect to the state socket. Returns `None` (logged at debug)
/// when the socket is absent or refuses, so the caller backs off and retries.
async fn connect(path: &Path) -> Option<UnixStream> {
    match UnixStream::connect(path).await {
        Ok(s) => {
            tracing::debug!(path = %path.display(), "state socket connected");
            Some(s)
        }
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "state socket absent; will retry");
            None
        }
    }
}

/// Consume the vehicle-state snapshot stream to EOF (or until the writer channel
/// closes or shutdown fires), emitting telemetry and transition frames.
///
/// Each frame is read by the shared state reader, which auto-detects v1 newline
/// JSON versus v2 length-prefixed msgpack per frame and skips a single
/// malformed-but-frame-aligned snapshot internally, so one bad snapshot never
/// ends the tap. A clean EOF at a frame boundary returns so the caller
/// reconnects; an unrecoverable framing/IO error is logged and returns likewise.
///
/// This is the injectable seam: `reader` is any async byte source, so a test
/// feeds synthetic snapshots from a fixture without a live socket.
async fn process_stream<R>(
    mut reader: R,
    tx: &mpsc::Sender<IngestFrame>,
    prev: &mut PrevState,
    shutdown: &mut Shutdown,
) where
    R: AsyncRead + Unpin,
{
    loop {
        let read = tokio::select! {
            biased;
            _ = shutdown.recv() => return,
            r = read_state_value(&mut reader) => r,
        };
        match read {
            Ok(Some(snapshot)) => {
                if emit_snapshot(&snapshot, prev, tx).await.is_err() {
                    // The writer side is gone; stop.
                    return;
                }
            }
            Ok(None) => return, // clean EOF at a frame boundary
            Err(e) => {
                tracing::debug!(error = %e, "state stream read error");
                return;
            }
        }
    }
}

/// Emit every frame derived from one snapshot: arm/disarm and mode-change events
/// (emitted before the metrics so the writer opens the flight session ahead of
/// the rows that belong to it), then one telemetry frame per present metric —
/// the metrics only when this snapshot's sample is due.
///
/// The asymmetry is deliberate. A transition is a discrete fact that happened
/// once; dropping one would lose an arm or a mode change and break the flight
/// session it drives. A metric is a sample of a continuous quantity, and the
/// next snapshot carries it again. So transitions are never sampled and metrics
/// always are.
///
/// Returns `Err(())` when the writer channel has closed.
async fn emit_snapshot(
    snapshot: &Value,
    prev: &mut PrevState,
    tx: &mpsc::Sender<IngestFrame>,
) -> Result<(), ()> {
    let ts = now_us();

    // The router publishes its defaults (disarmed, all zeros) before the first
    // heartbeat and its last values after the link is lost: neither is a
    // reading, so nothing is taken from a snapshot without a live heartbeat.
    let alive = snapshot.get("mavlink_alive") == Some(&Value::Bool(true));

    // Arm/disarm: a transition drives the flight session through the writer. A
    // board that speaks MSP sends no heartbeat; its own flag stands in, and is
    // null while unknown.
    let armed_key = if alive { "armed" } else { "fc_msp_armed" };
    let armed = snapshot.get(armed_key).and_then(Value::as_bool);
    if let Some(now_armed) = armed {
        let was = prev.armed;
        if was != Some(now_armed) {
            let reason = if now_armed { "arm" } else { "disarm" };
            let mut ev = EventFrame::new(ts, "state.arm", SOURCE_STATE, Level::Info);
            ev.detail
                .insert("reason".to_string(), rmpv::Value::from(reason));
            send(tx, IngestFrame::Event(ev)).await?;
        }
        prev.armed = Some(now_armed);
    }

    // Mode change: record the from/to pair.
    let mode = snapshot
        .get("mode")
        .filter(|_| alive)
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(now_mode) = mode {
        if prev.mode.as_deref() != Some(now_mode.as_str()) {
            let mut ev = EventFrame::new(ts, "mode.change", SOURCE_STATE, Level::Info);
            if let Some(from) = &prev.mode {
                ev.detail
                    .insert("from".to_string(), rmpv::Value::from(from.clone()));
            }
            ev.detail
                .insert("to".to_string(), rmpv::Value::from(now_mode.clone()));
            send(tx, IngestFrame::Event(ev)).await?;
            prev.mode = Some(now_mode);
        }
    }

    // Scalar telemetry: one metric per present numeric field, on the sample
    // cadence. Checked after the transitions above so a snapshot that carries
    // both still records the transition.
    if !alive || !prev.metrics_due(Instant::now()) {
        return Ok(());
    }
    let position_current = snapshot
        .get("position_age_ms")
        .and_then(Value::as_u64)
        .is_some_and(|age| age <= MAX_POSITION_AGE_MS);
    for m in METRICS {
        if m.path.starts_with("position.") && !position_current {
            continue;
        }
        if let Some(value) = lookup_number(snapshot, m.path) {
            let mut frame = TelemetryFrame::new(ts, m.key, value);
            frame
                .tags
                .insert("sample".to_string(), rmpv::Value::from("state_tick"));
            send(tx, IngestFrame::Telemetry(frame)).await?;
        }
    }
    Ok(())
}

/// Send one frame, mapping a closed channel to `Err(())`. A bounded await is
/// fine here: the state cadence is ~10 Hz and the writer drains far faster, so
/// the send rarely waits, and the tap is its own task that must not stall the
/// flight stack only because it never touches it.
async fn send(tx: &mpsc::Sender<IngestFrame>, frame: IngestFrame) -> Result<(), ()> {
    tx.send(frame).await.map_err(|_| ())
}

/// Resolve a dotted path (`battery.voltage`) to an `f64`, accepting JSON numbers
/// and booleans (booleans map to 1.0/0.0 so an `armed`-style flag could be a
/// metric if ever mapped). Returns `None` for an absent path or a non-numeric
/// leaf, so only present numeric fields are emitted.
fn lookup_number(root: &Value, path: &str) -> Option<f64> {
    let mut cur = root;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    match cur {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
