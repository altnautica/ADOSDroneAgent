//! One camera's trackers: the single-object lock and the multi-object tracker.

use ados_protocol::framebus::{BoundingBox, Detection, TrackState};
use ados_vision::mot::{describe, Features, MotConfig, MultiObjectTracker, SearchArea, FEAT_DIM};
use ados_vision::tracker::{SingleObjectTracker, TrackUpdate, TrackerConfig};

use super::designate::CONTINUE_MAX_LOSS_MS;
use super::subject::{Designation, DesignationOrigin};
use super::tracking::bbox_iou;

/// One camera's trackers, under one lock: the single-object lock that owns
/// the designated subject's lock state (coast, ambiguity hold, crop pass), and
/// the multi-object tracker that owns every published `track_id`.
///
/// The lock is the authority on which box is the subject: on a measured frame
/// the multi-object tracker is made to agree with it
/// ([`MultiObjectTracker::bind`]), so the subject's box always carries the id
/// [`super::VisionEngine::designate`] returned and no id ever sits on two
/// boxes.
pub(super) struct CameraTracks {
    pub sot: SingleObjectTracker,
    pub mot: MultiObjectTracker,
    /// The lock's single-object id and the published id it maps to.
    bridge: Option<(u64, u32)>,
    /// This frame's appearance descriptors, reused across frames.
    features: Vec<Option<Features>>,
    /// Who made the last designation, kept through a loss.
    origin: Option<DesignationOrigin>,
    /// When the designated subject was last measured (or designated), ADOS ms.
    measured_ms: Option<u64>,
}

impl CameraTracks {
    pub(super) fn new(cfg: TrackerConfig) -> Self {
        Self {
            sot: SingleObjectTracker::new(cfg),
            mot: MultiObjectTracker::new(MotConfig::default()),
            bridge: None,
            features: Vec::new(),
            origin: None,
            measured_ms: None,
        }
    }

    /// The camera turned since the last frame: move both trackers. Returns the
    /// lock's shift (see [`SingleObjectTracker::move_with_camera`]).
    pub(super) fn move_with_camera(
        &mut self,
        to_new_frame: impl Fn(f32, f32) -> Option<(f32, f32)>,
    ) -> Option<(f32, f32)> {
        self.mot.warp(&to_new_frame);
        self.sot.move_with_camera(&to_new_frame)
    }

    pub(super) fn lock_id(&self) -> Option<u64> {
        let sot = self.sot.current_id()?;
        self.bridge
            .filter(|&(s, _)| s == sot)
            .map(|(_, w)| u64::from(w))
    }

    /// Lock onto `target` by `origin`, at ADOS time `now_ms`.
    pub(super) fn designate(
        &mut self,
        target: &Detection,
        origin: DesignationOrigin,
        now_ms: u64,
    ) -> Option<u64> {
        let bbox = target.bbox.as_ref()?;
        let sot = self.sot.designate(target)?;
        let id = self.mot.designate(bbox, &target.class_label);
        self.bridge = Some((sot, id));
        self.origin = Some(origin);
        self.measured_ms = Some(now_ms);
        Some(u64::from(id))
    }

    pub(super) fn reset_lock(&mut self, cfg: TrackerConfig) {
        self.sot = SingleObjectTracker::new(cfg);
        self.mot.clear_designation();
        self.bridge = None;
        self.origin = None;
        self.measured_ms = None;
    }

    /// The subject the multi-object tracker holds designated, and who
    /// designated it.
    pub(super) fn designation(&self) -> Option<Designation> {
        Some(Designation {
            id: self.mot.designated_id()?,
            origin: self.origin?,
        })
    }

    /// Whether the camera tracks anything: a lock, or anyone with an id.
    pub(super) fn holds_any(&self) -> bool {
        self.sot.current_id().is_some() || self.mot.tracks().next().is_some()
    }

    /// The lock measured its designated subject, at ADOS time `now_ms`.
    pub(super) fn note_measured(&mut self, now_ms: u64) {
        self.measured_ms = Some(now_ms);
    }

    /// Whether a plugin may carry the operator's designation on at `now_ms`:
    /// the last one was the operator's, and its subject was measured recently
    /// enough to still be the one meant.
    pub(super) fn continues_operator(&self, now_ms: u64) -> bool {
        self.origin == Some(DesignationOrigin::Operator)
            && self
                .measured_ms
                .is_some_and(|t| now_ms.saturating_sub(t) < CONTINUE_MAX_LOSS_MS)
    }

    /// Advance the multi-object tracker on boxes looked for in `area` (`None`:
    /// the whole frame), describing every box from `pixels` while it holds a
    /// designated subject to re-identify.
    pub(super) fn update_mot(
        &mut self,
        detections: &[Detection],
        pixels: Option<(&[u8], u32, u32)>,
        ts_ns: Option<u64>,
        area: Option<&SearchArea<'_>>,
    ) {
        self.features.clear();
        if let (Some((frame, w, h)), Some(_)) = (pixels, self.mot.designated_id()) {
            self.features.extend(detections.iter().map(|d| {
                let mut f = [0.0; FEAT_DIM];
                d.bbox
                    .as_ref()
                    .is_some_and(|b| describe(frame, w, h, b, &mut f))
                    .then_some(f)
            }));
        }
        self.mot.update_in(detections, &self.features, ts_ns, area);
    }

    /// Stamp this frame's tracking onto its detections. Every detection the
    /// multi-object tracker took carries its `track_state` and, once confirmed,
    /// its `track_id` (and the subject's `appearance_id`); one it did not take
    /// carries none. The lock's object additionally carries `lock_state` and
    /// `assoc_confidence`, on its matching input box (measured frame) or on the
    /// lock's predicted box appended to the batch (coast or ambiguity hold),
    /// which then alone carries the lock's id. Only an operator-designated lock
    /// presents a lock state: an automatically seeded one (the most-confident
    /// auto-pick) is tracked but never presented as locked, so a follow
    /// behavior only ever engages a target the operator actually designated.
    pub(super) fn stamp(
        &mut self,
        mut detections: Vec<Detection>,
        update: TrackUpdate,
    ) -> Vec<Detection> {
        let lock = update.detection.map(|locked| {
            let at = update
                .measured
                .then(|| {
                    locked
                        .bbox
                        .as_ref()
                        .and_then(|b| best_overlap_index(&detections, b))
                })
                .flatten();
            (locked, at)
        });
        // Settle the lock's published id first: binding it may move ids
        // between tracks. The report carries the lock's id even on the frame
        // that declares it lost, when the tracker no longer holds one.
        let mut lock_id = None;
        let sot = lock
            .as_ref()
            .and_then(|(l, _)| l.track_id)
            .or(update.track_id);
        if let (Some((_, at)), Some(sot)) = (&lock, sot) {
            let bridged = self.bridge.filter(|&(s, _)| s == sot).map(|(_, w)| w);
            lock_id = match (*at, bridged) {
                (Some(i), Some(w)) => {
                    self.mot.bind(i, w);
                    Some(w)
                }
                (Some(i), None) => self.mot.confirm_at(i),
                (None, b) => b,
            };
            if let Some(w) = lock_id {
                self.bridge = Some((sot, w));
            }
        }
        for (i, d) in detections.iter_mut().enumerate() {
            let out = self.mot.output(i);
            d.track_id = out.and_then(|o| o.track_id).map(u64::from);
            d.track_state = out.map(|o| o.state);
            d.appearance_id = out.and_then(|o| o.appearance_id);
        }
        let Some((mut locked, at)) = lock else {
            return detections;
        };
        if !update.operator_designated {
            locked.lock_state = None;
        }
        locked.track_id = lock_id.map(u64::from);
        match at {
            Some(i) => {
                let d = &mut detections[i];
                d.track_id = locked.track_id;
                d.lock_state = locked.lock_state;
                d.assoc_confidence = locked.assoc_confidence;
            }
            None => {
                if locked.track_id.is_some() {
                    for d in detections
                        .iter_mut()
                        .filter(|d| d.track_id == locked.track_id)
                    {
                        d.track_id = None;
                    }
                }
                locked.track_state = Some(TrackState::Lost);
                locked.appearance_id = lock_id.and_then(|w| self.mot.appearance_id(w));
                detections.push(locked);
            }
        }
        detections
    }
}

/// The index of the detection with the greatest IoU against `bbox`, or `None`
/// when the list is empty or nothing overlaps at all.
fn best_overlap_index(detections: &[Detection], bbox: &BoundingBox) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, d) in detections.iter().enumerate() {
        // A box-less percept can never overlap the tracked box.
        let Some(db) = d.bbox.as_ref() else {
            continue;
        };
        let i_o_u = bbox_iou(db, bbox);
        if i_o_u > 0.0 && best.is_none_or(|(_, b)| i_o_u > b) {
            best = Some((i, i_o_u));
        }
    }
    best.map(|(i, _)| i)
}
