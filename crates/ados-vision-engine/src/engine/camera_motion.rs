//! The camera's own turn, taken out of the tracker's motion.
//!
//! A camera fixed to the vehicle turns with it. Between two detector batches
//! (about 3 Hz) a vehicle that pitches to fly, or yaws to keep a subject in
//! view, moves everything in the image by up to a few hundred pixels, far
//! more than the subject itself moves. To a box tracker that looks like the
//! subject jumping: the box lands outside the gate, the lock coasts and has
//! to re-confirm. Before each batch the engine asks the flight controller's
//! attitude history how the vehicle was turned when this frame and the
//! previous batch's frame were exposed, and moves the camera's track to
//! where that turn put its line of sight
//! ([`ados_vision::tracker::SingleObjectTracker::move_with_camera`]). The
//! tracker then predicts, gates and crops around where the subject is now.
//!
//! The camera's own pose at the two exposures ([`VisionEngine::camera_pose_at`])
//! goes in too, so a gimbal's turn is taken out as well, and a stabilised camera
//! the vehicle turned under moves nothing. A camera with no usable pose, or a
//! frame the attitude history does not cover, is tracked as it is.

use std::collections::HashMap;
use std::sync::Arc;

use ados_protocol::camera_pose::{CameraPose, PoseFeed};
use ados_protocol::framebus::{FrameDescriptor, TIMEBASE_SIM};

use super::VisionEngine;
use crate::depth::feed::{Attitude, FrameTime};
use crate::depth::geometry::CameraGeometry;

/// Per camera: the vehicle's attitude and the camera's geometry at the last
/// batch's frame, and the batches the track was moved on.
#[derive(Debug, Default)]
pub(super) struct CameraMotion {
    /// The flight controller runs on the simulation clock, the one a
    /// simulated camera stamps its frames' exposure with (a software-in-the-
    /// loop autopilot driven by the simulator). A frame with a simulation
    /// timestamp then reads the attitude at its exposure directly.
    fc_on_sim_clock: bool,
    last: HashMap<String, (Attitude, CameraGeometry)>,
    moves: HashMap<String, u64>,
}

/// When `desc` was exposed, on the clock the attitude history reads.
pub(super) fn frame_time(desc: &FrameDescriptor, fc_on_sim_clock: bool) -> FrameTime {
    match desc.ts_sensor_ns {
        Some(ns) if fc_on_sim_clock && desc.timebase == TIMEBASE_SIM => {
            FrameTime::FlightController(ns as f64 / 1e6)
        }
        _ => FrameTime::Host(desc.ts_ns as f64 / 1e6),
    }
}

impl VisionEngine {
    fn camera_motion(&self) -> std::sync::MutexGuard<'_, CameraMotion> {
        self.camera_motion
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Say whether the flight controller runs on the simulation clock (once,
    /// at start).
    pub fn set_fc_on_sim_clock(&self, on: bool) {
        self.camera_motion().fc_on_sim_clock = on;
    }

    /// Where each camera points; the pose reader writes it.
    pub fn camera_poses(&self) -> Arc<PoseFeed> {
        self.camera_poses.clone()
    }

    /// Batches on which `camera_id`'s track was moved with the camera.
    pub(super) fn turn_moves(&self, camera_id: &str) -> u64 {
        self.camera_motion()
            .moves
            .get(camera_id)
            .copied()
            .unwrap_or(0)
    }

    /// When `desc` was exposed, on the clock the flight controller's histories
    /// read.
    pub(super) fn exposed_at(&self, desc: &FrameDescriptor) -> FrameTime {
        frame_time(desc, self.fc_on_sim_clock())
    }

    /// Where `desc`'s camera pointed and how wide it saw when the frame was
    /// exposed; `None` when no pose covers that instant.
    pub(super) fn camera_pose_at(&self, desc: &FrameDescriptor) -> Option<CameraPose> {
        let host_ns = match self.exposed_at(desc) {
            FrameTime::Host(_) => desc.ts_ns,
            at => self
                .range_feed
                .received_at(at)
                .map_or(desc.ts_ns, |ms| (ms * 1e6) as u64),
        };
        self.camera_poses.at(&desc.camera_id, host_ns)
    }

    /// Whether the flight controller runs on the simulation clock.
    pub(super) fn fc_on_sim_clock(&self) -> bool {
        self.camera_motion().fc_on_sim_clock
    }

    /// Before the batch on `desc`: move the camera's track by the vehicle's
    /// turn since the previous batch's frame. Returns the shift applied, in
    /// pixels; `None` when there was nothing to move (no tracker, no usable pose
    /// or no attitude for this frame or the last, no track).
    pub(super) async fn move_track_with_camera(
        &self,
        desc: &FrameDescriptor,
    ) -> Option<(f32, f32)> {
        if !self.tracker_enabled || desc.width == 0 || desc.height == 0 {
            return None;
        }
        let to = self
            .range_feed
            .attitude_at(self.exposed_at(desc))
            .and_then(|at| {
                let pose = self.camera_pose_at(desc)?;
                Some((at, CameraGeometry::of(&pose, Some(&at))?))
            });
        let from = {
            let mut m = self.camera_motion();
            match to {
                Some(now) => m.last.insert(desc.camera_id.clone(), now),
                None => m.last.remove(&desc.camera_id),
            }
        };
        let ((from, seen_from), (to, seen_to)) = from.zip(to)?;
        let (w, h) = (desc.width as f32, desc.height as f32);
        let (before, now) = (seen_from.projector(w / h), seen_to.projector(w / h));
        let shift = self
            .trackers
            .lock()
            .await
            .get_mut(&desc.camera_id)?
            .move_with_camera(|x, y| {
                before
                    .turned(x / w, y / h, &from, &now, &to)
                    .map(|(u, v)| (u * w, v * h))
            })?;
        *self
            .camera_motion()
            .moves
            .entry(desc.camera_id.clone())
            .or_default() += 1;
        Some(shift)
    }
}
