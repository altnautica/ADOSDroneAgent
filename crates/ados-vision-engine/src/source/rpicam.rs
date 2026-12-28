//! A Raspberry Pi ribbon camera, owned by the engine.
//!
//! The Pi 5 exposes a CSI sensor only through libcamera, never as a V4L2 node
//! that streams finished frames, so one `rpicam-vid` runs per camera and writes
//! raw YUV 4:2:0 frames to its stdout. There is no framing: a frame is exactly
//! `width * height * 3 / 2` bytes, read straight into a pooled buffer. That
//! holds only while `rpicam-vid` adds no row padding, which is why the width
//! must be a multiple of 64
//! (`CaptureCamera::capture_refusal`, checked before the camera is given to
//! this source).
//!
//! `rpicam-vid` delivers raw frames in full-range BT.601; the frame bus carries
//! YUV limited range, so each frame is brought to it in place.
//!
//! The entry's `rotation`, `hflip` and `vflip` are applied by `rpicam-vid`, and
//! not again by the encoder that reads the frame bus: detections, picks by
//! position and the picture on screen all share one orientation. It is also the
//! one the camera pose is stated for: the pose says where the lens points, for a
//! picture whose bottom edge is the camera's down, which is what turning the
//! picture of a camera mounted upside down restores.
//!
//! The raw stream carries no timestamps and no sequence numbers, so a frame's
//! `ts_ns` is its arrival on the host monotonic clock and it cannot be joined
//! to a trigger record.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{BufferPool, BufferReturn, FrameSource, RawFrame};
use crate::ring::FrameTiming;
use crate::work_status::silence_reason;
use ados_proc::lines::BoundedLines;
use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use ados_protocol::framebus::{mono_ns, FrameFormat};
use anyhow::{anyhow, Context, Result};
use tokio::io::AsyncReadExt;
use tokio::process::ChildStdout;

const PROGRAM: &str = "rpicam-vid";

/// The only format it delivers.
const FORMAT: FrameFormat = FrameFormat::Yuv420p;

/// How long one frame may take to arrive whole before the camera counts as
/// silent and is reopened.
const FRAME_SILENCE: Duration = Duration::from_secs(3);

/// How many of the last messages of `rpicam-vid` an error carries.
const LOG_LINES: usize = 3;

/// How long the last messages may take to drain once the process is dead.
const LOG_DRAIN: Duration = Duration::from_millis(500);

/// What a ribbon camera is opened with.
#[derive(Debug, Clone, PartialEq)]
pub struct RpicamSettings {
    /// The camera's index in `rpicam-hello --list-cameras`.
    pub camera: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub exposure_us: Option<u32>,
    pub gain: Option<f32>,
    /// 0 or 180: `rpicam-vid` turns the picture by no other angle.
    pub rotation: u32,
    pub hflip: bool,
    pub vflip: bool,
}

impl RpicamSettings {
    fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "--codec",
            "yuv420",
            "--width",
            &self.width.to_string(),
            "--height",
            &self.height.to_string(),
            "--framerate",
            &self.fps.to_string(),
            "--timeout",
            "0",
            "--nopreview",
            // Errors only: the progress lines would fill the kept messages.
            "--verbose=0",
            // Without it the tail of each frame waits in the stdio buffer for
            // the next frame.
            "--flush",
            "--camera",
            &self.camera.to_string(),
        ]
        .map(String::from)
        .into();
        if let Some(us) = self.exposure_us {
            args.extend(["--shutter".into(), us.to_string()]);
        }
        if let Some(gain) = self.gain {
            args.extend(["--gain".into(), gain.to_string()]);
        }
        if self.rotation != 0 {
            args.extend(["--rotation".into(), self.rotation.to_string()]);
        }
        for (on, flag) in [(self.hflip, "--hflip"), (self.vflip, "--vflip")] {
            if on {
                args.push(flag.into());
            }
        }
        args.extend(["-o".into(), "-".into()]);
        args
    }
}

/// The last messages of the process, newest last.
type Log = Arc<Mutex<VecDeque<String>>>;

/// A live capture. Dropping it kills the process group.
struct Running {
    child: GroupChild,
    frames: ChildStdout,
    log: Log,
    drain: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.drain.abort();
    }
}

impl Running {
    fn spawn(program: &str, camera_id: &str, settings: &RpicamSettings) -> Result<Self> {
        let args = settings.args();
        let mut child = GroupChild::spawn(
            &format!("rpicam-{camera_id}"),
            Spec {
                program,
                args: &args,
                stdout: StdoutMode::Piped,
                stderr: StderrMode::Piped,
            },
        )
        .with_context(|| format!("{program} did not start"))?;
        let frames = child
            .take_stdout()
            .ok_or_else(|| anyhow!("{program} has no stdout"))?;
        let stderr = child
            .take_stderr()
            .ok_or_else(|| anyhow!("{program} has no stderr"))?;
        let log = Log::default();
        let kept = log.clone();
        let drain = tokio::spawn(async move {
            let mut lines = BoundedLines::new(stderr);
            while let Some(line) = lines.next_line().await {
                let Some(text) = message(&line) else {
                    continue;
                };
                let mut log = kept.lock().expect("log lock");
                if log.len() == LOG_LINES {
                    log.pop_front();
                }
                log.push_back(text.to_string());
            }
        });
        Ok(Self {
            child,
            frames,
            log,
            drain,
        })
    }

    /// End the capture and say why: `reason` and the process's last messages.
    /// The process is reaped before this returns, so the camera is free for
    /// the next open.
    async fn fail(mut self, reason: String) -> anyhow::Error {
        self.child.kill().await;
        let _ = tokio::time::timeout(LOG_DRAIN, &mut self.drain).await;
        let log = self.log.lock().expect("log lock");
        if log.is_empty() {
            return anyhow!(reason);
        }
        let said: Vec<&str> = log.iter().map(String::as_str).collect();
        anyhow!("{reason}: {}", said.join("; "))
    }
}

/// The message of a stderr line, or `None` for a blank or informational one.
/// The camera library prefixes its lines with `[uptime] [thread]`, which would
/// make every attempt's error read as a new one.
fn message(line: &str) -> Option<&str> {
    let mut text = line.trim();
    while let Some((_, after)) = text.strip_prefix('[').and_then(|t| t.split_once(']')) {
        text = after.trim_start();
    }
    let chatter = ["INFO", "DEBUG"].iter().any(|l| text.starts_with(l));
    (!text.is_empty() && !chatter).then_some(text)
}

/// The capture source of one ribbon camera.
pub struct RpicamSource {
    camera_id: String,
    settings: RpicamSettings,
    program: String,
    pool: BufferPool,
    running: Option<Running>,
}

impl RpicamSource {
    pub fn new(camera_id: impl Into<String>, settings: RpicamSettings) -> Self {
        Self {
            camera_id: camera_id.into(),
            settings,
            program: PROGRAM.to_string(),
            pool: BufferPool::new(),
            running: None,
        }
    }

    pub fn settings(&self) -> &RpicamSettings {
        &self.settings
    }
}

impl FrameSource for RpicamSource {
    async fn next_frame(&mut self) -> Result<RawFrame> {
        // Taken out for the read: a call cancelled mid-frame would leave the
        // stream off its frame boundary, so it ends the capture instead.
        let mut running = match self.running.take() {
            Some(running) => running,
            None => Running::spawn(&self.program, &self.camera_id, &self.settings)?,
        };
        let s = &self.settings;
        let mut data = self.pool.take(FORMAT.frame_bytes(s.width, s.height));
        let read = tokio::time::timeout(FRAME_SILENCE, running.frames.read_exact(&mut data));
        let reason = match read.await {
            Ok(Ok(_)) => {
                let timing = FrameTiming::host(mono_ns());
                crate::yuv::limit_range_420(&mut data, s.width as usize * s.height as usize);
                self.running = Some(running);
                return Ok(RawFrame {
                    dropped_corrupt: 0,
                    width: s.width,
                    height: s.height,
                    format: FORMAT,
                    data,
                    timing,
                });
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                format!("{PROGRAM} ended")
            }
            Ok(Err(e)) => format!("{PROGRAM} could not be read: {e}"),
            Err(_) => silence_reason(FRAME_SILENCE),
        };
        self.pool.recycler().give(data);
        Err(running.fail(reason).await)
    }

    fn camera_id(&self) -> &str {
        &self.camera_id
    }
    fn recycler(&self) -> BufferReturn {
        self.pool.recycler()
    }
}

#[cfg(all(test, unix))]
#[path = "rpicam_tests.rs"]
mod tests;
