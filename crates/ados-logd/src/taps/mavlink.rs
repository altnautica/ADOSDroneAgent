//! The raw-frame tap.
//!
//! Connects to the MAVLink frame broadcast, deframes the v2 records (4-byte
//! big-endian length, 8-byte receive-time header, raw frame), and records a
//! rate-limited sample of them as [`EventFrame`]s for deep diagnosis. This is
//! the durable counterpart to the raw frame stream that is otherwise only on
//! the network relay and lost the moment the link drops.
//!
//! Deliberately shallow: it reads only the frame header (magic, length, sysid,
//! compid, msgid) and a short truncated head of the payload. It does NOT run a
//! semantic message decoder. The semantic arm/mode/flight-session signals come
//! from the state tap; this tap is the byte-level flight recorder, sampled so it
//! does not write the full firehose to flash.
//!
//! Connection management and frame processing are split for testability:
//! [`process_frames`] consumes any async byte source (a fixture file, a socket
//! half, an in-memory pipe), so a test feeds synthetic length-prefixed frames
//! without a live socket. [`run_mavlink_tap`] wraps it with the connect-then-
//! reconnect loop the daemon spawns, paced by the fixed local-socket retry. The socket being absent is
//! normal (no agent on a host, an idle agent before the router is up) and is
//! logged at debug, not as an error. It only ever reads.

use std::path::Path;
use std::time::Duration;

use ados_protocol::local_socket::UnixStream;
use base64::Engine;
use tokio::io::AsyncRead;
use tokio::sync::mpsc;
use tokio::time::Instant;

use ados_protocol::logd::{EventFrame, IngestFrame, Level};
use ados_protocol::mavlink_socket::read_frame;

use super::{Shutdown, SOURCE_MAVLINK};
use crate::writer::now_us;
use ados_protocol::retry::LOCAL_SOCKET;

/// MAVLink v1 start-of-frame magic.
const MAGIC_V1: u8 = 0xfe;
/// MAVLink v2 start-of-frame magic.
const MAGIC_V2: u8 = 0xfd;

/// How many leading payload bytes are captured in the event detail. Enough to
/// tell the message apart and see a hint of its contents during diagnosis,
/// small enough that the sampled stream is cheap on flash.
const PAYLOAD_HEAD_BYTES: usize = 32;

/// Default sample rate: emit at most one frame event per second. Sized so the
/// raw recorder is a low-rate trail, not the full firehose; tunable per the
/// config surface.
pub const DEFAULT_SAMPLE_HZ: f64 = 1.0;

/// The decoded-enough view of one raw frame: the fields the tap records without
/// running a semantic decoder.
struct FrameHead {
    /// The MAVLink protocol version inferred from the magic byte (1 or 2).
    version: u8,
    /// Message id.
    msgid: u32,
    /// System id of the sender.
    sysid: u8,
    /// Component id of the sender.
    compid: u8,
    /// Declared payload length.
    payload_len: usize,
}

/// Run the raw-frame tap until `shutdown` resolves.
///
/// Connects to `socket_path`, samples the frame stream at `sample_hz`, and
/// reconnects at the fixed local-socket pace on any disconnect or an absent socket. A
/// non-positive `sample_hz` is clamped to the default so a misconfiguration
/// cannot disable sampling silently or divide by zero.
pub async fn run_mavlink_tap(
    socket_path: impl AsRef<Path>,
    tx: mpsc::Sender<IngestFrame>,
    sample_hz: f64,
    mut shutdown: Shutdown,
) {
    let socket_path = socket_path.as_ref();
    let interval = sample_interval(sample_hz);
    tracing::info!(
        path = %socket_path.display(),
        sample_hz,
        "frame tap started"
    );
    loop {
        tokio::select! {
            biased;
            _ = shutdown.recv() => {
                tracing::info!("frame tap stopping");
                return;
            }
            connected = connect(socket_path) => {
                match connected {
                    Some(stream) => {
                        process_frames(stream, &tx, interval, &mut shutdown).await;
                        if tx.is_closed() {
                            return;
                        }
                    }
                    None => {
                        let wait = LOCAL_SOCKET.wait();
                        tokio::select! {
                            _ = shutdown.recv() => {
                                tracing::info!("frame tap stopping");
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

/// The minimum spacing between emitted frame events for a given sample rate.
fn sample_interval(sample_hz: f64) -> Duration {
    let hz = if sample_hz.is_finite() && sample_hz > 0.0 {
        sample_hz
    } else {
        DEFAULT_SAMPLE_HZ
    };
    Duration::from_secs_f64(1.0 / hz)
}

/// Try once to connect. Returns `None` (logged at debug) when the socket is
/// absent or refuses, so the caller backs off and retries.
async fn connect(path: &Path) -> Option<UnixStream> {
    match UnixStream::connect(path).await {
        Ok(s) => {
            tracing::debug!(path = %path.display(), "frame socket connected");
            Some(s)
        }
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "frame socket absent; will retry");
            None
        }
    }
}

/// Deframe and sample a raw-frame stream to EOF (or until the writer channel
/// closes or shutdown fires). At most one frame is emitted per `interval`; the
/// rest advance the deframer but produce no row, so the sampled trail stays
/// bounded regardless of the link rate.
///
/// This is the injectable seam: `reader` is any async byte source.
async fn process_frames<R>(
    mut reader: R,
    tx: &mpsc::Sender<IngestFrame>,
    interval: Duration,
    shutdown: &mut Shutdown,
) where
    R: AsyncRead + Unpin,
{
    // Allow the first frame immediately by seeding the last-emit time one full
    // interval in the past.
    let mut last_emit = Instant::now()
        .checked_sub(interval)
        .unwrap_or_else(Instant::now);
    loop {
        let next = tokio::select! {
            biased;
            _ = shutdown.recv() => return,
            r = read_frame(&mut reader) => r,
        };
        match next {
            Ok(Some(record)) => {
                let now = Instant::now();
                if now.duration_since(last_emit) < interval {
                    // Within the sample window: count nothing, drop the frame.
                    continue;
                }
                last_emit = now;
                let event = build_event(&record.frame, record.rx_mono_ns);
                if tx.send(IngestFrame::Event(event)).await.is_err() {
                    return; // writer side gone
                }
            }
            Ok(None) => return, // clean EOF
            Err(e) => {
                tracing::debug!(error = %e, "frame stream read error");
                return;
            }
        }
    }
}

/// Build the event row for one sampled raw frame received by the router at
/// host monotonic `rx_mono_ns`. A frame too short to carry a header still
/// yields an event (with `payload_len=0` and whatever head bytes exist) so a
/// truncated or malformed frame is recorded rather than dropped silently.
fn build_event(payload: &[u8], rx_mono_ns: u64) -> EventFrame {
    let ts = now_us();
    let mut ev = EventFrame::new(ts, "mavlink.frame", SOURCE_MAVLINK, Level::Trace);
    let head_len = payload.len().min(PAYLOAD_HEAD_BYTES);
    let head_b64 = base64::engine::general_purpose::STANDARD.encode(&payload[..head_len]);
    ev.detail
        .insert("rx_mono_ns".to_string(), rmpv::Value::from(rx_mono_ns));
    ev.detail.insert(
        "frame_bytes".to_string(),
        rmpv::Value::from(payload.len() as u64),
    );
    ev.detail
        .insert("payload_head".to_string(), rmpv::Value::from(head_b64));
    if let Some(h) = parse_header(payload) {
        ev.detail.insert(
            "mav_version".to_string(),
            rmpv::Value::from(h.version as u64),
        );
        ev.detail
            .insert("msgid".to_string(), rmpv::Value::from(h.msgid as u64));
        ev.detail
            .insert("sysid".to_string(), rmpv::Value::from(h.sysid as u64));
        ev.detail
            .insert("compid".to_string(), rmpv::Value::from(h.compid as u64));
        ev.detail.insert(
            "payload_len".to_string(),
            rmpv::Value::from(h.payload_len as u64),
        );
    }
    ev
}

/// Parse just enough of a raw frame header to identify the message. Supports
/// both wire versions; returns `None` for an unrecognized magic or a frame too
/// short to carry the version's header. No semantic payload decoding.
///
/// v1 header: `fe len seq sysid compid msgid` (6 bytes), msgid one byte.
/// v2 header: `fd len incompat compat seq sysid compid msgid(3 LE)` (10 bytes),
/// msgid three little-endian bytes.
fn parse_header(payload: &[u8]) -> Option<FrameHead> {
    match payload.first().copied()? {
        MAGIC_V1 if payload.len() >= 6 => Some(FrameHead {
            version: 1,
            payload_len: payload[1] as usize,
            sysid: payload[3],
            compid: payload[4],
            msgid: payload[5] as u32,
        }),
        MAGIC_V2 if payload.len() >= 10 => {
            let msgid =
                (payload[7] as u32) | ((payload[8] as u32) << 8) | ((payload[9] as u32) << 16);
            Some(FrameHead {
                version: 2,
                payload_len: payload[1] as usize,
                sysid: payload[5],
                compid: payload[6],
                msgid,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
