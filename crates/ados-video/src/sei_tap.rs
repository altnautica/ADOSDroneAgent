//! Headless SEI latency tap.
//!
//! An `ffmpeg` session copies the local `main` stream to raw Annex-B on its
//! stdout (no transcode); [`run`] walks those bytes for the latency SEI the
//! in-process injector stamps and keeps rolling stats, written to the
//! `lcd-latency` sidecar at most once a second, while `/api/video/latency`
//! reads it.
//!
//! On a node following the simulator's clock the frames are a simulated
//! camera's, each carrying the World Engine frame identity SEI with its
//! `sim_time_ns`: the tap then reports a frame's age on ADOS time (sim now
//! minus the frame's sim time), the only latency that means anything when sim
//! time runs at N x wall time. `clock` in the file says which (`sim` or
//! `wall`), and `sim_time_ns` carries the newest frame's sim time.
//!
//! The orchestrator owns the session: one `ffmpeg` per retry tick at most,
//! spawned only while `main` has a publisher. The tap is best-effort: a read
//! error or an `ffmpeg` exit ends the session and the file stops updating,
//! which the route reports as stale.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_protocol::simclock::SimFeed;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt};

pub mod parse;

use parse::{parse_sei_latency_ns, parse_we_frame_id};

/// EWMA smoothing factor of the latency stats.
const EWMA_ALPHA: f64 = 0.25;
/// Read size of the ffmpeg stdout pipe.
const READ_CHUNK: usize = 64 * 1024;
/// How often the rolling stats are written.
const PERSIST_INTERVAL: Duration = Duration::from_secs(1);
/// A sample older than this (or from the future) is clock skew or a stale
/// buffer, not latency.
const MAX_SAMPLE_NS: u64 = 60_000_000_000;

/// The tap `ffmpeg`'s arguments: read `pipe_uri` over TCP and write its video
/// as raw Annex-B H.264 to stdout. `-i` marks the URI as this process's INPUT,
/// which keeps it out of the publisher orphan sweep.
pub fn sei_tap_args(pipe_uri: &str) -> Vec<String> {
    [
        "-loglevel",
        "error",
        "-fflags",
        "nobuffer",
        "-flags",
        "low_delay",
        "-rtsp_transport",
        "tcp",
        "-i",
        pipe_uri,
        "-c:v",
        "copy",
        "-f",
        "h264",
        "pipe:1",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// The latency file body.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LatencyPayload {
    pub latency_ms: Option<f64>,
    pub latency_ewma_ms: Option<f64>,
    /// Samples since the previous payload.
    pub samples: u64,
    pub source: &'static str,
    /// `sim` when latency is a frame's age on ADOS time, else `wall`.
    pub clock: &'static str,
    pub sim_time_ns: Option<u64>,
}

/// The tap's rolling latency state.
pub struct SeiTap {
    /// ADOS time on a node following the simulator's clock; `None` on wall.
    sim_clock: Option<Arc<SimFeed>>,
    ewma_ms: Option<f64>,
    last_ms: Option<f64>,
    samples: u64,
    samples_at_last_payload: u64,
    /// The newest simulated frame's sim time.
    last_sim_time_ns: Option<u64>,
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

impl SeiTap {
    pub fn new(sim_clock: Option<Arc<SimFeed>>) -> Self {
        Self {
            sim_clock,
            ewma_ms: None,
            last_ms: None,
            samples: 0,
            samples_at_last_payload: 0,
            last_sim_time_ns: None,
        }
    }

    pub fn clock(&self) -> &'static str {
        if self.sim_clock.is_some() {
            "sim"
        } else {
            "wall"
        }
    }

    /// Read the newest marker in `data` into the rolling stats; `wall_now_ns`
    /// is this host's wall clock. On the sim clock the latency is a simulated
    /// frame's age on ADOS time; on wall time it is the latency SEI's stamp
    /// against the host clock (stamp-to-readback: muxing, publish and
    /// drone-side buffering, the injector sits after the encoder). Returns
    /// true when `data` held a marker (the caller drops the bytes read).
    pub fn take_sample(&mut self, data: &[u8], wall_now_ns: u64) -> bool {
        let frame = parse_we_frame_id(data);
        let stamp = parse_sei_latency_ns(data);
        if frame.is_none() && stamp.is_none() {
            return false;
        }
        if let Some(f) = frame {
            self.last_sim_time_ns = Some(f.sim_time_ns);
        }
        let delta_ns = if let Some(feed) = &self.sim_clock {
            let (Some(f), Some(now)) = (frame, feed.sim_ns()) else {
                return true;
            };
            if feed.is_stale() {
                return true;
            }
            // Within one grant ADOS time may not have reached the frame yet.
            match now.checked_sub(f.sim_time_ns) {
                Some(d) if d <= MAX_SAMPLE_NS => d,
                _ => return true,
            }
        } else {
            let Some(stamp) = stamp else {
                return true;
            };
            match wall_now_ns.checked_sub(stamp) {
                Some(d) if d > 0 && d <= MAX_SAMPLE_NS => d,
                _ => return true,
            }
        };
        let ms = delta_ns as f64 / 1_000_000.0;
        self.last_ms = Some(ms);
        self.samples += 1;
        self.ewma_ms = Some(match self.ewma_ms {
            None => ms,
            Some(prev) => EWMA_ALPHA * ms + (1.0 - EWMA_ALPHA) * prev,
        });
        true
    }

    /// The rolling stats as written to the latency file; `samples` counts
    /// since the previous call.
    pub fn payload(&mut self) -> LatencyPayload {
        let samples = self.samples - self.samples_at_last_payload;
        self.samples_at_last_payload = self.samples;
        LatencyPayload {
            latency_ms: self.last_ms.map(round2),
            latency_ewma_ms: self.ewma_ms.map(round2),
            samples,
            source: "sei",
            clock: self.clock(),
            sim_time_ns: self.last_sim_time_ns,
        }
    }

    fn persist(&mut self, path: &Path) {
        let body = self.payload();
        if let Err(e) = ados_protocol::sidecar::write_json_atomic(path, &body, 0o644) {
            tracing::warn!(error = %e, "headless_sei_tap_persist_failed");
        }
    }
}

/// One tap session: read Annex-B from `stdout` (the tap ffmpeg's) until it
/// ends, writing the stats to `output` at most once per [`PERSIST_INTERVAL`].
pub async fn run<R: AsyncRead + Unpin>(mut stdout: R, mut tap: SeiTap, output: PathBuf) {
    let mut buf: Vec<u8> = Vec::with_capacity(4 * READ_CHUNK);
    let mut chunk = vec![0u8; READ_CHUNK];
    let mut last_flush = Instant::now();
    loop {
        let n = match stdout.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(error = %e, "headless_sei_tap_read_failed");
                break;
            }
        };
        buf.extend_from_slice(&chunk[..n]);
        // Keep the freshest bytes once the buffer outgrows a few access
        // units; the next marker most likely lands near them.
        if buf.len() > 4 * READ_CHUNK {
            buf.drain(..buf.len() - 2 * READ_CHUNK);
        }
        if !tap.take_sample(&buf, crate::sei::wall_clock_ns()) {
            continue;
        }
        // Past the parsed marker, so the next read does not find it again.
        buf.clear();
        if last_flush.elapsed() >= PERSIST_INTERVAL {
            tap.persist(&output);
            last_flush = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests;
