//! The RGB view of a YUV frame, for the models and the trackers.
//!
//! A ribbon camera publishes YUV 4:2:0, which the encoder reads as is. Every
//! model backend, the crop pass, the colour histogram and the tracker read
//! packed RGB, so a frame that one of them is about to look at is converted
//! once, into a reused buffer. Frames nobody infers on are never converted.

use super::*;
use crate::source::BufferReturn;

/// A frame converted to `rgb24`. Its buffer goes back to the engine on drop.
pub(super) struct RgbFrame {
    data: Vec<u8>,
    back: BufferReturn,
}

impl RgbFrame {
    pub(super) fn pixels(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for RgbFrame {
    fn drop(&mut self) {
        self.back.give(std::mem::take(&mut self.data));
    }
}

impl VisionEngine {
    /// `frame` as `rgb24`, or `None` when it needs no conversion or has none
    /// (it is not a whole 4:2:0 frame): the caller then uses it as it is.
    pub(super) fn to_rgb24(
        &self,
        frame: &[u8],
        width: u32,
        height: u32,
        format: FrameFormat,
    ) -> Option<RgbFrame> {
        if !matches!(format, FrameFormat::Yuv420p | FrameFormat::Nv12) {
            return None;
        }
        let (mut data, back) = {
            let mut pool = self
                .rgb_pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let len = FrameFormat::Rgb24.frame_bytes(width, height);
            (pool.take(len), pool.recycler())
        };
        let (w, h) = (width as usize, height as usize);
        let done = run_blocking(|| crate::yuv::rgb24_from_420(format, frame, w, h, &mut data));
        let rgb = RgbFrame { data, back };
        done.then_some(rgb)
    }

    /// Whether `model_id` reads `rgb24` frames.
    pub(super) async fn reads_rgb24(&self, model_id: &str) -> bool {
        self.models
            .lock()
            .await
            .get(model_id)
            .is_some_and(|m| m.meta.input_format == FrameFormat::Rgb24)
    }
}

#[cfg(test)]
#[path = "rgb_frame_tests.rs"]
mod tests;
