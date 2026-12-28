//! The `framebus://<camera_id>` encoder input.
//!
//! A camera marked `capture: true` belongs to the vision engine, which is then
//! the only process that opens its device or URL. Its frames still reach the
//! encoders: the engine publishes every frame into a shared-memory ring and
//! announces it on `vision-frames.sock`; a [`FramebusFeed`] here subscribes to
//! those descriptors, reads each frame out of the ring and writes the raw
//! pixels into a named pipe, `framebus-<camera_id>.fifo` in the run dir. The
//! encoder argv reads that pipe as raw video (`-f rawvideo` for ffmpeg,
//! `filesrc ! rawvideoparse` for GStreamer), so a framebus leg runs through
//! the same encoder families, mediamtx paths and health ladders as any other.
//!
//! The feed writes whole frames only and starts a fresh frame boundary on every
//! open of the pipe, so an encoder that dies and respawns never reads a frame
//! split across two runs. Frames wait in a short queue (four frames, the
//! oldest dropped when it is full) and are
//! written at their capture cadence: the encoder stamps each frame with the
//! time it reads it, so a burst from the source is spaced back out instead of
//! reaching the viewer bunched. Frames that never reach the pipe are counted
//! ([`FeedStats`]) and published in the pipeline sidecar.
//!
//! A pipe has one reader. The second encode of a dual-encode drone therefore
//! names a reader of its own, `framebus://<camera_id>/grid`, and gets its own
//! feed and pipe (`framebus-<camera_id>.grid.fifo`): one encoder stopping,
//! restarting or falling behind never costs the other a frame.

use std::path::PathBuf;

use ados_link_model::encoder::GRID_PATH;
use ados_protocol::framebus::FrameFormat;

/// The source of a second encoder reading the same camera as `source`.
pub fn second_reader(source: &str) -> String {
    format!("{source}/{GRID_PATH}")
}

/// Split a feed id, `<camera_id>` or `<camera_id>/<reader>`.
pub fn split_feed(feed: &str) -> (&str, Option<&str>) {
    match feed.split_once('/') {
        Some((camera, reader)) => (camera, Some(reader)),
        None => (feed, None),
    }
}

/// Run-dir file name of the named pipe the encoder reading `feed` opens.
pub fn fifo_path(feed: &str) -> PathBuf {
    let stem = feed.replace('/', ".");
    ados_protocol::paths::run_dir().join(format!("framebus-{stem}.fifo"))
}

/// The vision engine's frame-descriptor broadcast socket.
pub fn frames_socket_path() -> PathBuf {
    ados_protocol::paths::vision_frames_sock()
}

/// The GStreamer `rawvideoparse format=` of a raw frame-bus format.
/// `rawvideoparse` has no Bayer formats, so a Bayer mosaic is parsed as the
/// grey image of the same byte layout: the preview shows the raw mosaic.
pub fn gst_raw_format(format: FrameFormat) -> &'static str {
    match format {
        FrameFormat::Rgb24 => "rgb",
        FrameFormat::Nv12 => "nv12",
        FrameFormat::Yuv420p => "i420",
        FrameFormat::Gray8 | FrameFormat::BayerRggb8 => "gray8",
        FrameFormat::Gray16 | FrameFormat::BayerRggb16 => "gray16-le",
    }
}

/// What one feed has done since it started, as the pipeline sidecar carries it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FeedStats {
    pub camera_id: String,
    /// The media path fed when it is not the camera's own: `grid` for the second
    /// encode of a dual-encode drone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Frames written whole to the encoder's pipe.
    pub frames_written: u64,
    /// Frames of this camera that never reached the pipe, counted from the
    /// gaps in the frame ids written (a full queue, a recycled ring slot, or a
    /// frame the feed never saw). Counted while an encoder reads the pipe.
    pub frames_skipped: u64,
    /// Frames whose ring slot the vision engine had already reused by the
    /// time the feed read it (the seqlock check failed). Part of
    /// `frames_skipped`.
    pub seqlock_misses: u64,
    /// Frames dropped because the queue was full. Part of `frames_skipped`.
    pub queue_overflows: u64,
    /// The de-jitter hold now applied over the fastest recent transit, ms.
    pub hold_ms: f64,
}

#[cfg(target_os = "linux")]
mod feed;
#[cfg(target_os = "linux")]
mod pace;
#[cfg(target_os = "linux")]
pub use feed::{FeedSpec, FramebusFeed};

/// The feeds a node runs, by feed id: one per encoder reading the frame bus.
#[derive(Default)]
pub struct Feeds {
    #[cfg(target_os = "linux")]
    running: std::collections::HashMap<String, FramebusFeed>,
}

impl Feeds {
    /// Run exactly one feed per `(feed id, raw input)` in `want`. A feed whose
    /// geometry changed is restarted; a feed no longer wanted stops.
    pub fn reconcile(&mut self, want: &[(String, crate::encoder::RawInput)]) {
        #[cfg(target_os = "linux")]
        {
            self.running.retain(|id, feed| {
                want.iter().any(|(w, raw)| {
                    let s = feed.spec();
                    w == id
                        && (s.format, s.width, s.height, s.fps)
                            == (raw.format, raw.width, raw.height, raw.fps)
                })
            });
            for (id, raw) in want {
                if self.running.contains_key(id) {
                    continue;
                }
                let spec = FeedSpec::new(id, raw.format, raw.width, raw.height, raw.fps);
                match FramebusFeed::spawn(spec) {
                    Ok(feed) => {
                        tracing::info!(feed = %id, "framebus_feed_started");
                        self.running.insert(id.clone(), feed);
                    }
                    Err(e) => {
                        tracing::warn!(feed = %id, error = %e, "framebus_feed_start_failed")
                    }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        if !want.is_empty() {
            tracing::warn!("framebus_feed_unavailable: the frame-bus input needs Linux");
        }
    }

    /// Give the encoder about to read `feed_id`'s pipe a fresh one (see
    /// [`FramebusFeed::renew`]). An id with no feed is a no-op.
    pub fn renew(&self, feed_id: &str) {
        #[cfg(target_os = "linux")]
        if let Some(feed) = self.running.get(feed_id) {
            if let Err(e) = feed.renew() {
                tracing::warn!(feed = %feed_id, error = %e, "framebus_fifo_renew_failed");
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = feed_id;
    }

    /// Move every feed onto a fresh pipe before the encoders reading them are
    /// stopped. The writer lets go of the old pipe, so an encoder blocked
    /// reading it (its camera silent, no frame to read) gets end-of-file and
    /// exits at once; SIGTERM alone cannot reach it until a frame arrives.
    pub fn renew_all(&self) {
        #[cfg(target_os = "linux")]
        for id in self.running.keys() {
            self.renew(id);
        }
    }

    /// Every running feed's counters, ordered by camera id, the camera's own
    /// path first.
    pub fn stats(&self) -> Vec<FeedStats> {
        #[cfg(target_os = "linux")]
        {
            let mut out: Vec<FeedStats> = self.running.values().map(FramebusFeed::stats).collect();
            out.sort_by(|a, b| (&a.camera_id, &a.output).cmp(&(&b.camera_id, &b.output)));
            out
        }
        #[cfg(not(target_os = "linux"))]
        Vec::new()
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "framebus_input/feed_tests.rs"]
mod feed_tests;
