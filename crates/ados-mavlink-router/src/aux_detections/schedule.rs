//! Which batch goes out when: per camera, the newest one, at most one per
//! [`MIN_SEND_INTERVAL`], and always covering the whole frame.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use ados_protocol::detections_radio::MIN_SEND_INTERVAL;
use ados_protocol::framebus::{BoundingBox, Detection, DetectionBatch};

/// A batch captured longer ago than this is not current: the engine replays its
/// last one to a new subscriber, however old. The same bound says how long a
/// whole-frame box outlives its batch beside crop passes.
const MAX_AGE_MS: i64 = 1000;

#[derive(Debug, Default)]
struct Camera {
    /// The newest batch not yet sent. A newer one replaces it.
    waiting: Option<Arc<DetectionBatch>>,
    /// The newest batch that looked at the whole frame.
    whole: Option<Arc<DetectionBatch>>,
    /// When the next batch may go; `None` before the first.
    earliest: Option<Instant>,
}

/// The per-camera schedule.
#[derive(Debug, Default)]
pub(super) struct Schedule {
    cameras: BTreeMap<String, Camera>,
}

impl Schedule {
    /// Take a batch the engine published at `now` (`now_ms` on the batch's own
    /// clock). It replaces the camera's waiting one.
    pub(super) fn offer(&mut self, batch: DetectionBatch, now: Instant, now_ms: i64) {
        if now_ms.saturating_sub(batch.ts_ms) > MAX_AGE_MS {
            return;
        }
        if !self.cameras.contains_key(&batch.camera_id) {
            self.cameras
                .insert(batch.camera_id.clone(), Camera::default());
        }
        let Some(camera) = self.cameras.get_mut(&batch.camera_id) else {
            return;
        };
        let batch = match batch.crop_window {
            None => {
                let whole = Arc::new(batch);
                camera.whole = Some(whole.clone());
                whole
            }
            Some(window) => Arc::new(over_whole_frame(batch, window, camera.whole.as_deref())),
        };
        camera.waiting = Some(batch);
        camera.earliest.get_or_insert(now);
    }

    /// When the next waiting batch may go.
    pub(super) fn next_due(&self) -> Option<Instant> {
        self.cameras
            .values()
            .filter(|c| c.waiting.is_some())
            .filter_map(|c| c.earliest)
            .min()
    }

    /// Every batch that may go at `now`.
    pub(super) fn take_due(&mut self, now: Instant) -> Vec<Arc<DetectionBatch>> {
        self.cameras
            .values_mut()
            .filter(|c| c.earliest.is_some_and(|at| now >= at))
            .filter_map(|c| {
                let batch = c.waiting.take()?;
                c.earliest = Some(now + MIN_SEND_INTERVAL);
                Some(batch)
            })
            .collect()
    }

    /// Forget every camera not in `wanted`.
    pub(super) fn keep_only(&mut self, wanted: &BTreeSet<String>) {
        self.cameras.retain(|id, _| wanted.contains(id));
    }
}

/// A crop-pass batch as a whole-frame one: its own boxes, plus those of the
/// camera's last whole-frame batch that lie outside the window it looked in.
///
/// The compact form has no crop window, so the merge a reader of the full form
/// does for itself has to happen before it is sent. A crop's own boxes alone
/// would erase everything outside the window.
fn over_whole_frame(
    mut crop: DetectionBatch,
    window: BoundingBox,
    whole: Option<&DetectionBatch>,
) -> DetectionBatch {
    crop.crop_window = None;
    let Some(whole) = whole.filter(|w| {
        w.model_id == crop.model_id && crop.ts_ms.saturating_sub(w.ts_ms) <= MAX_AGE_MS
    }) else {
        return crop;
    };
    let seen: BTreeSet<u64> = crop.detections.iter().filter_map(|d| d.track_id).collect();
    let kept = whole
        .detections
        .iter()
        .filter(|d| !d.track_id.is_some_and(|id| seen.contains(&id)) && !centred_in(d, window));
    crop.detections.extend(kept.cloned());
    crop
}

fn centred_in(d: &Detection, window: BoundingBox) -> bool {
    let Some(b) = d.bbox else {
        return false;
    };
    let (cx, cy) = (b.x + b.width / 2.0, b.y + b.height / 2.0);
    cx >= window.x
        && cx < window.x + window.width
        && cy >= window.y
        && cy < window.y + window.height
}
