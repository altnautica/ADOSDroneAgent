//! The detector passes of one batch, and what they found where.

use super::batch_times::BatchTimes;
use super::crop::{merge_crop, BatchPlan, CropPass, CROP_DUPLICATE_IOU};
use super::tracking::bbox_iou;
use super::*;

/// The boxes of a pass, by confidence.
#[derive(Debug, Default)]
pub(super) struct Found {
    /// At the pass's own threshold or above: published and locked on.
    pub(super) detections: Vec<Detection>,
    /// Below it, down to the tracker's floor: they only keep a track the
    /// tracker already holds alive, and are never published. Empty when the
    /// tracker is off.
    pub(super) weak: Vec<Detection>,
}

impl Found {
    /// Split `found` at `min_conf`, dropping what is below `weak_from`.
    pub(super) fn split(found: Vec<Detection>, min_conf: f32, weak_from: f32) -> Self {
        let mut out = Self::default();
        for d in found {
            if d.confidence >= min_conf {
                out.detections.push(d);
            } else if d.confidence >= weak_from {
                out.weak.push(d);
            }
        }
        out
    }

    /// Add the crop pass's boxes, one box per object: a weak box over a
    /// published one is the same object seen by the other pass.
    fn merge(&mut self, crop: Found) {
        merge_crop(&mut self.detections, crop.detections);
        merge_crop(&mut self.weak, crop.weak);
        let strong = &self.detections;
        self.weak.retain(|w| {
            !strong.iter().any(|d| {
                d.class_label == w.class_label
                    && d.bbox
                        .zip(w.bbox)
                        .is_some_and(|(a, b)| bbox_iou(&a, &b) > CROP_DUPLICATE_IOU)
            })
        });
    }
}

/// One batch's passes: what they found, where they looked and what it cost.
#[derive(Debug, Default)]
pub(super) struct Looked<'a> {
    pub(super) found: Found,
    /// The crop pass when it alone ran; `None` when the whole frame did.
    pub(super) only: Option<&'a CropPass>,
    /// The passes' inference time.
    pub(super) infer_ms: f32,
}

impl VisionEngine {
    /// Run the passes `plan` names on `frame`. A failed crop pass costs only
    /// the crop: whatever the whole frame found stands, and a crop-only batch
    /// runs the whole frame instead, so a failing crop never reads as an empty
    /// window to the tracker or an overlay. An error is a whole-frame pass
    /// that failed: the batch looked at nothing.
    pub(super) async fn run_passes<'a>(
        &self,
        model_id: &str,
        desc: &FrameDescriptor,
        frame: &[u8],
        plan: &'a BatchPlan,
        times: &mut BatchTimes,
    ) -> Result<Looked<'a>> {
        let mut looked = Looked::default();
        if plan.whole {
            self.run_whole_pass(model_id, desc, frame, plan, times, &mut looked)
                .await?;
        }
        let Some(crop) = &plan.crop else {
            return Ok(looked);
        };
        match self.run_crop_pass(model_id, desc, frame, crop).await {
            Ok((found, ms, stages)) => {
                times.crop_ms = Some(ms);
                times.add_stages(stages);
                looked.infer_ms += ms;
                looked.found.merge(found);
                looked.only = (!plan.whole).then_some(crop);
            }
            Err(e) => {
                tracing::warn!(model = %crop.model_id, camera = %desc.camera_id, error = %e, "designated_crop_infer_failed");
                if !plan.whole {
                    self.run_whole_pass(model_id, desc, frame, plan, times, &mut looked)
                        .await?;
                }
            }
        }
        Ok(looked)
    }

    /// The whole-frame pass of a batch: its boxes and time on `looked`, its
    /// stages on `times`, and a hit counted while a designated track is live.
    async fn run_whole_pass(
        &self,
        model_id: &str,
        desc: &FrameDescriptor,
        frame: &[u8],
        plan: &BatchPlan,
        times: &mut BatchTimes,
        looked: &mut Looked<'_>,
    ) -> Result<()> {
        let pass = self
            .run_pass(model_id, frame, desc.width, desc.height, desc.format, None)
            .await?;
        looked.found = pass.result?;
        looked.infer_ms += pass.latency_ms;
        times.full_frame_ms = Some(pass.latency_ms);
        times.add_stages(pass.stages);
        if let Some(subject) = &plan.subject {
            self.note_whole_pass(&desc.camera_id, subject, &looked.found.detections);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "passes_tests.rs"]
mod tests;
