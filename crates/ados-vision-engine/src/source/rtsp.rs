//! An `rtsp://` capture camera: a simulated rig's camera, owned by the engine.
//!
//! One `ffmpeg` pulls the stream and copies its H.264 out as Annex-B, with the
//! parameter sets written in-band before every keyframe ([`demuxer_args`]); this
//! source splits it into NAL units, reads the World Engine frame identity out
//! of each frame's SEI ([`crate::sei`]) and forwards the bytes to a second
//! `ffmpeg` that decodes them to raw frames. Each decoded frame pairs, in
//! order, with the identity read off its access unit: the encoder emits no
//! B-frames, so decode order is presentation order. Forwarding starts at the
//! first IDR picture, because a decoder drops the pictures before it and the
//! pairing would otherwise slip, and the decoder runs with
//! `-fps_mode passthrough` so it never duplicates or drops a frame to fit a
//! constant rate. When the pairing is lost anyway (the decoder falls more than
//! [`pairing::MAX_PENDING`] pictures behind, or emits a frame no picture accounts for)
//! both processes are torn down and the stream restarts at the next IDR,
//! rather than pairing later frames with the wrong identity.
//!
//! A frame with an identity is stamped `ts_sensor_ns = sim_time_ns`,
//! `trigger_seq = seq`, timebase sim, and its arrival is reported to the clock
//! as a host↔sim time pair. When the simulated sensor hub publishes the
//! trigger of that sequence, the frame's `ts_ns` is the trigger's mid-exposure
//! host time; otherwise it is the arrival time.

use std::sync::{Arc, Mutex};

use super::{BufferPool, BufferReturn, FrameSource, RawFrame};
use crate::sei::AnnexBScanner;
use crate::trigger::CameraTriggers;
use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use ados_protocol::framebus::{mono_ns, FrameFormat};
use ados_sensorbus::{Kind, Publisher, SyncObs, SyncSource};
use anyhow::{anyhow, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdout};

mod args;
mod pairing;

use args::{decoder_args, demuxer_args, DemuxProbe};
use pairing::{frame_timing, AccessUnits, Pairing};

/// Read size off the demuxer.
const CHUNK: usize = 64 * 1024;

/// Reports host↔simulation time pairs to the clock on the sensor bus.
#[derive(Clone, Default)]
pub struct SimClock {
    publisher: Option<Publisher>,
}

impl SimClock {
    /// Publish pairs through `publisher` (the node runs against a simulator).
    pub fn publishing(publisher: Publisher) -> Self {
        Self {
            publisher: Some(publisher),
        }
    }

    /// One pair: at host monotonic `host_ns` the frame of `sim_time_ns` arrived.
    pub fn observe(&self, host_ns: u64, sim_time_ns: u64) {
        let Some(p) = &self.publisher else {
            return;
        };
        let Ok(source_ns) = i64::try_from(sim_time_ns) else {
            return;
        };
        p.msgpack(
            Kind::Sync,
            SyncSource::Sim.id(),
            &SyncObs {
                source: SyncSource::Sim,
                host_ns,
                source_ns,
                rtt_ns: 0,
                sim_time: true,
            },
        );
    }
}

/// Why an RTSP camera cannot be opened in `format`: the decoder converts to
/// RGB, YUV or grey; a Bayer mosaic is only ever a decoder input.
pub fn check_format(format: FrameFormat) -> Result<()> {
    if format.is_bayer() {
        return Err(anyhow!(
            "an rtsp:// camera cannot deliver {format:?}: the stream decodes to \
             rgb24, nv12, yuv420p, gray8 or gray16 only"
        ));
    }
    Ok(())
}

/// What an RTSP capture is opened with.
#[derive(Debug, Clone, PartialEq)]
pub struct RtspSettings {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub format: FrameFormat,
    /// ffmpeg decode and filter threads (`vision.decode_threads`).
    pub decode_threads: u32,
}

struct Running {
    /// The demuxer leads the pair's process group: dropping it kills both.
    _demux: GroupChild,
    _decode: Child,
    frames: ChildStdout,
    pending: Arc<Mutex<Pairing>>,
    pump: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.pump.abort();
    }
}

/// The RTSP capture source for one camera.
pub struct RtspSource {
    camera_id: String,
    settings: RtspSettings,
    triggers: Option<CameraTriggers>,
    sim: SimClock,
    pool: BufferPool,
    running: Option<Running>,
    /// How the next demuxer probes the stream: quick until a quick open has
    /// failed before delivering a frame.
    probe: DemuxProbe,
    /// Whether this source has delivered a frame.
    delivered: bool,
}

impl RtspSource {
    pub fn new(
        camera_id: impl Into<String>,
        settings: RtspSettings,
        triggers: Option<CameraTriggers>,
        sim: SimClock,
    ) -> Self {
        Self {
            camera_id: camera_id.into(),
            settings,
            triggers,
            sim,
            pool: BufferPool::new(),
            running: None,
            probe: DemuxProbe::Quick,
            delivered: false,
        }
    }

    fn spawn(&self) -> Result<Running> {
        let s = &self.settings;
        check_format(s.format)?;
        let demux_args = demuxer_args(&s.url, self.probe);
        let mut demux = GroupChild::spawn(
            "rtsp-demux",
            Spec {
                program: "ffmpeg",
                args: &demux_args,
                stdout: StdoutMode::Piped,
                stderr: StderrMode::Null,
            },
        )?;
        let decode_args = decoder_args(s);
        let mut decode = demux.spawn_joined(
            Spec {
                program: "ffmpeg",
                args: &decode_args,
                stdout: StdoutMode::Piped,
                stderr: StderrMode::Null,
            },
            true,
        )?;
        let mut annexb = demux
            .take_stdout()
            .ok_or_else(|| anyhow!("demuxer has no stdout"))?;
        let mut sink = decode
            .stdin
            .take()
            .ok_or_else(|| anyhow!("decoder has no stdin"))?;
        let frames = decode
            .stdout
            .take()
            .ok_or_else(|| anyhow!("decoder has no stdout"))?;
        let pending = Arc::new(Mutex::new(Pairing::default()));
        let queue = pending.clone();
        let pump = tokio::spawn(async move {
            let mut scanner = AnnexBScanner::default();
            let mut units = AccessUnits::default();
            let mut buf = vec![0u8; CHUNK];
            loop {
                let n = match annexb.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                scanner.push(&buf[..n]);
                let now = mono_ns();
                while let Some(nal) = scanner.next_nal() {
                    let (forward, picture) = units.on_nal(&nal, now);
                    if let Some(p) = picture {
                        queue.lock().expect("pending lock").push(p);
                    }
                    if forward
                        && (sink.write_all(&[0, 0, 0, 1]).await.is_err()
                            || sink.write_all(&nal).await.is_err())
                    {
                        return;
                    }
                }
            }
        });
        Ok(Running {
            _demux: demux,
            _decode: decode,
            frames,
            pending,
            pump,
        })
    }
}

impl FrameSource for RtspSource {
    async fn next_frame(&mut self) -> Result<RawFrame> {
        let bytes = self
            .settings
            .format
            .frame_bytes(self.settings.width, self.settings.height);
        let mut data = self.pool.take(bytes);
        loop {
            if self.running.is_none() {
                self.running = Some(self.spawn()?);
            }
            let running = self.running.as_mut().expect("spawned above");
            let Err(e) = running.frames.read_exact(&mut data).await else {
                break;
            };
            self.running = None;
            if self.delivered || self.probe == DemuxProbe::Full {
                return Err(e.into());
            }
            // The quick open needs the parameter sets in the SDP; a stream
            // that carries them only in-band fails it at once. Probe it.
            tracing::info!(camera = %self.camera_id, "rtsp_quick_open_failed; reopening with a stream probe");
            self.probe = DemuxProbe::Full;
        }
        self.delivered = true;
        let running = self.running.as_mut().expect("read from above");
        let now = mono_ns();
        let popped = running.pending.lock().expect("pending lock").pop();
        let Ok(pending) = popped else {
            // Restart both processes; the next frames realign at an IDR.
            self.running = None;
            self.pool.recycler().give(data);
            tracing::warn!(camera = %self.camera_id, "rtsp_frame_pairing_lost; restarting the stream");
            return Err(anyhow!("frame pairing lost; restarting the stream"));
        };
        let timing = frame_timing(Some(pending), now, self.triggers.as_mut());
        if let Some(sim) = timing.ts_sensor_ns {
            self.sim.observe(pending.arrival_ns, sim);
        }
        Ok(RawFrame {
            width: self.settings.width,
            height: self.settings.height,
            format: self.settings.format,
            data,
            timing,
            dropped_corrupt: 0,
        })
    }

    fn camera_id(&self) -> &str {
        &self.camera_id
    }
    fn recycler(&self) -> BufferReturn {
        self.pool.recycler()
    }
}

#[cfg(test)]
#[path = "rtsp_tests.rs"]
mod tests;

// Runs the real `ffmpeg` (the agent's runtime dependency), as the decoder test
// in `tests` does.
#[cfg(all(test, target_os = "linux"))]
#[path = "rtsp_server_tests.rs"]
mod server_tests;
