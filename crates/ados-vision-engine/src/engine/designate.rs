//! Designation: locking a camera's tracker onto the subject an operator or a
//! plugin picked, and carrying the operator's on through a loss.

use ados_protocol::framebus::TrackState;
use ados_protocol::vision_rpc::DesignateTrack;

use super::camera_tracks::CameraTracks;
use super::*;

/// The longest loss a plugin may continue the operator's designation over, ms.
/// Past it the box is a new subject of the plugin's own.
pub(super) const CONTINUE_MAX_LOSS_MS: u64 = 30_000;

/// Why a designation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignateRefusal {
    /// The tracker is off: nothing would hold the lock.
    TrackerOff,
    /// The named track is no longer in view.
    TrackGone,
}

impl std::fmt::Display for DesignateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TrackerOff => "tracker_off",
            Self::TrackGone => "track_gone",
        })
    }
}

impl std::error::Error for DesignateRefusal {}

/// A designation taken: the published id the subject carries from now on
/// (`None` for a target with no box), and whether it carries the operator's
/// designation on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Designated {
    pub track_id: Option<u64>,
    pub continued: bool,
}

impl VisionEngine {
    /// Whether the engine tracks its detections: without it nothing carries a
    /// track id and no subject can be designated.
    pub fn tracker_enabled(&self) -> bool {
        self.tracker_enabled
    }

    /// The id the camera's lock currently holds (confirmed or coasting), as it
    /// is published, if any. The operator/GCS reads this to know whether a
    /// target is locked.
    pub async fn current_track(&self, camera_id: &str) -> Option<u64> {
        self.trackers
            .lock()
            .await
            .get(camera_id)
            .and_then(CameraTracks::lock_id)
    }

    /// Operator designation of a box: [`Self::designate_as`] with nothing but
    /// the target. `None` when it was refused or the target has no box.
    pub async fn designate(&self, camera_id: &str, target: &Detection) -> Option<u64> {
        let req = DesignateTrack {
            camera_id: camera_id.to_string(),
            target: target.clone(),
            track_id: None,
            continues: false,
            motion_lease: false,
        };
        self.designate_as(&req, DesignationOrigin::Operator)
            .await
            .ok()?
            .track_id
    }

    /// Lock the camera's tracker onto the subject `req` names, overriding the
    /// auto-lock: the object in its box, or, when it names a track, that track
    /// wherever it is by now. The subject takes a fresh id from the
    /// multi-object tracker. Builds the camera's tracker if it does not exist
    /// yet. The designation also holds detection on for the camera (the
    /// policy's designation hold), so the lock has detections to follow, and
    /// asks the capture loop for a batch on the next frame
    /// ([`Self::take_designation`]), so the first locked box follows the tap by
    /// one frame and one crop pass.
    ///
    /// Only an operator's designation has its subject's world state published
    /// (`vision.subject.v1`); a plugin's is tracked and locked the same, but
    /// never located. A plugin holding the pilot's motion lease may continue
    /// the operator's designation on a box it re-found: the camera's last
    /// designation was the operator's and its subject was last measured under
    /// [`CONTINUE_MAX_LOSS_MS`] ago. The designation then stays the operator's
    /// and the subject keeps the height learned for it, while a follow beacon
    /// earns its association again.
    pub async fn designate_as(
        &self,
        req: &DesignateTrack,
        origin: DesignationOrigin,
    ) -> Result<Designated, DesignateRefusal> {
        if !self.tracker_enabled {
            return Err(DesignateRefusal::TrackerOff);
        }
        let camera_id = req.camera_id.as_str();
        let now_ms = self.now_ms();
        let (track_id, continued) = {
            let mut trackers = self.trackers.lock().await;
            let picked = match req.track_id {
                Some(id) => Some(
                    trackers
                        .get(camera_id)
                        .and_then(|cam| in_view(cam, id, &req.target))
                        .ok_or(DesignateRefusal::TrackGone)?,
                ),
                None => None,
            };
            let cam = trackers
                .entry(camera_id.to_string())
                .or_insert_with(|| CameraTracks::new(self.tracker_cfg));
            let continued = req.continues && req.motion_lease && cam.continues_operator(now_ms);
            let origin = if continued {
                DesignationOrigin::Operator
            } else {
                origin
            };
            let target = picked.as_ref().unwrap_or(&req.target);
            (cam.designate(target, origin, now_ms), continued)
        };
        self.grant_designation(camera_id, now_ms);
        if let Some(id) = track_id {
            if continued {
                self.subject_runtime().carry_on(camera_id, id as u32);
            }
            self.note_designation(camera_id);
        }
        Ok(Designated {
            track_id,
            continued: continued && track_id.is_some(),
        })
    }

    /// Operator re-confirm: clear the ambiguity latch on the camera's tracker
    /// after the operator re-confirms the target out of band. Returns false when
    /// the camera has no tracker yet.
    pub async fn redesignate(&self, camera_id: &str) -> bool {
        match self.trackers.lock().await.get_mut(camera_id) {
            Some(t) => {
                t.sot.redesignate();
                true
            }
            None => false,
        }
    }

    /// Drop the camera's lock so the tracker re-seeds on the next detection.
    /// The multi-object tracker forgets the designated subject but keeps
    /// tracking everyone under their ids.
    pub async fn reset_track(&self, camera_id: &str) {
        if let Some(t) = self.trackers.lock().await.get_mut(camera_id) {
            t.reset_lock(self.tracker_cfg);
        }
    }
}

/// `target` moved onto track `id`'s box as it is now, under the track's class;
/// `None` when no such track is in view.
fn in_view(cam: &CameraTracks, id: u64, target: &Detection) -> Option<Detection> {
    let track = cam
        .mot
        .tracks()
        .find(|t| u64::from(t.id) == id && t.state != TrackState::Lost)?;
    Some(Detection {
        bbox: Some(track.bbox),
        class_label: track.class_label.to_string(),
        ..target.clone()
    })
}

#[cfg(test)]
#[path = "designate_tests.rs"]
mod tests;
