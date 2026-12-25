//! Where every camera points and how wide it sees (`camera.pose.v1`, seam N).
//!
//! The MAVLink router knows the gimbal's attitude, the camera's reported zoom
//! and the `cameras[]` roster, so it alone resolves them into one [`CameraPose`]
//! per camera and broadcasts them all as one [`CameraPoses`] record on
//! `camera-pose.sock`: 4-byte big-endian length-prefixed msgpack, the last
//! record replayed to a new client.
//!
//! **Reading it.** A pose belongs to an instant, `stamp_ns` on the host's
//! `CLOCK_MONOTONIC`. A frame is a few hundred milliseconds old by the time
//! its detections exist, so a reader keeps a [`PoseHistory`] and asks it for
//! the pose at the frame's exposure ([`PoseHistory::at`]). The vision engine
//! does that once per frame and stamps the answer on the `vision.detection`
//! batch, so a consumer of detections never looks one up itself.
//!
//! **Placing a pixel.** [`CameraPose::camera_to_ned`] and
//! [`CameraPose::ray_ned`] are the one camera chain every consumer shares. A
//! stabilised camera holds its pitch against the horizon: the vehicle's roll
//! and pitch do not turn it. A camera fixed to the body turns with the body.
//!
//! **Unknown.** What is not known is `None` and never guessed: a camera whose
//! `fov_deg` or `mount_pitch_deg` is not set is not `calibrated`, and a gimbal
//! or a zoom that reported and went silent leaves its values empty instead of
//! falling back to the mount. [`CameraPose::usable`] is the one test for
//! ranging on a camera.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The record version this module writes and reads, from the contract
/// registry.
pub const CAMERA_POSE_VERSION: u16 = crate::contracts::contract_version("camera.pose.v1")
    .expect("camera.pose.v1 is registered in contracts.toml");

/// The largest encoded record (a camera is about 200 bytes).
pub const CAMERA_POSE_MAX_BYTES: usize = 64 * 1024;

/// How far back a [`PoseHistory`] reaches, ns.
pub const HISTORY_NS: u64 = 4_000_000_000;

/// The longest gap between two poses of a gimballed camera interpolated
/// across, and the longest its newest pose stands for a later frame, ns.
pub const GIMBAL_MAX_GAP_NS: u64 = 250_000_000;

/// The same for a camera fixed to the airframe, whose pose does not change
/// between records, ns.
pub const FIXED_MAX_GAP_NS: u64 = 3_000_000_000;

/// A 3 x 3 matrix, row-major.
pub type Mat3 = [[f64; 3]; 3];

/// What `yaw_deg` is measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum YawFrame {
    /// The vehicle's nose.
    #[default]
    Vehicle,
    /// True north.
    Earth,
}

/// One camera's pose at one instant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraPose {
    /// The id the vision engine knows the camera by.
    pub camera_id: String,
    /// The instant the pose is for, host `CLOCK_MONOTONIC`.
    pub stamp_ns: u64,
    /// The camera's `fov_deg` and `mount_pitch_deg` are both set in
    /// `cameras[]`. `false` is "camera not calibrated".
    pub calibrated: bool,
    /// A gimbal carries the camera.
    pub gimbal: bool,
    /// Pitch (and roll) are held against the horizon.
    pub stabilised: bool,
    pub yaw_frame: YawFrame,
    /// Degrees, negative looks down: against the horizon while `stabilised`,
    /// else against the nose. `None` while unknown.
    pub pitch_deg: Option<f32>,
    /// Degrees clockwise seen from above. `None` while unknown.
    pub yaw_deg: Option<f32>,
    /// Horizontal field of view after zoom, degrees. `None` while unknown.
    pub hfov_deg: Option<f32>,
    /// Zoom factor, `1.0` for a lens that never reports one. `None` while
    /// unknown.
    pub zoom: Option<f32>,
}

impl CameraPose {
    /// A calibrated camera fixed to the airframe, looking along the nose
    /// pitched by `pitch_deg` (negative looks down).
    pub fn fixed(camera_id: &str, stamp_ns: u64, pitch_deg: f32, hfov_deg: f32) -> Self {
        Self {
            camera_id: camera_id.to_string(),
            stamp_ns,
            calibrated: true,
            gimbal: false,
            stabilised: false,
            yaw_frame: YawFrame::Vehicle,
            pitch_deg: Some(pitch_deg),
            yaw_deg: Some(0.0),
            hfov_deg: Some(hfov_deg),
            zoom: Some(1.0),
        }
    }

    /// Whether a sighting can be placed in the world with this pose: the
    /// camera is calibrated and its pitch, yaw and field of view are known.
    pub fn usable(&self) -> bool {
        self.angles().is_some() && self.half_width().is_some()
    }

    fn angles(&self) -> Option<(f64, f64)> {
        let (p, y) = (self.pitch_deg?, self.yaw_deg?);
        (self.calibrated && p.is_finite() && y.is_finite())
            .then(|| (f64::from(p).to_radians(), f64::from(y).to_radians()))
    }

    /// The tangent of half the horizontal field of view.
    fn half_width(&self) -> Option<f64> {
        let h = self.hfov_deg.filter(|h| *h > 0.0 && *h < 179.0)?;
        self.calibrated
            .then(|| (f64::from(h).to_radians() / 2.0).tan())
    }

    /// The camera's axes in the local NED frame for a vehicle at `attitude`
    /// (`[roll, pitch, yaw]`, radians): the columns are its forward, right and
    /// down axes. `None` unless the pose is [`usable`](Self::usable).
    pub fn camera_to_ned(&self, attitude: [f64; 3]) -> Option<Mat3> {
        self.half_width()?;
        let (pitch, yaw) = self.angles()?;
        let [r, p, y] = attitude;
        if !(r.is_finite() && p.is_finite() && y.is_finite()) {
            return None;
        }
        let tilt = ry(pitch);
        Some(if self.stabilised {
            let heading = match self.yaw_frame {
                YawFrame::Vehicle => y + yaw,
                YawFrame::Earth => yaw,
            };
            mul(&rz(heading), &tilt)
        } else {
            let from_nose = match self.yaw_frame {
                YawFrame::Vehicle => yaw,
                YawFrame::Earth => yaw - y,
            };
            mul(&mul(&body_to_ned(attitude), &rz(from_nose)), &tilt)
        })
    }

    /// The line of sight in local NED through image point `(u, v)`
    /// (normalised `0..1`, y down) of a frame `aspect` = width / height wide,
    /// for a vehicle at `attitude`. Its optical-axis component is 1, so the
    /// point at optical depth `z` is the camera's position plus `z` times it.
    /// `None` unless the pose is [`usable`](Self::usable).
    pub fn ray_ned(&self, u: f64, v: f64, aspect: f64, attitude: [f64; 3]) -> Option<[f64; 3]> {
        let half = self.half_width()?;
        let r = self.camera_to_ned(attitude)?;
        let y = (2.0 * u - 1.0) * half;
        let z = (2.0 * v - 1.0) * half / aspect;
        Some(std::array::from_fn(|i| r[i][0] + r[i][1] * y + r[i][2] * z))
    }

    /// The pose a fraction `f` of the way from `a` to `b`, stamped `stamp_ns`.
    /// The nearer of the two when they do not describe the same kind of
    /// pointing; a value unknown in either is unknown.
    fn between(a: &Self, b: &Self, f: f32, stamp_ns: u64) -> Self {
        let near = if f < 0.5 { a } else { b };
        let mut out = Self {
            stamp_ns,
            ..near.clone()
        };
        let alike = (a.calibrated, a.gimbal, a.stabilised, a.yaw_frame)
            == (b.calibrated, b.gimbal, b.stabilised, b.yaw_frame);
        if !alike {
            return out;
        }
        let lerp = |x: Option<f32>, y: Option<f32>| Some(x? + f * (y? - x?));
        out.pitch_deg = lerp(a.pitch_deg, b.pitch_deg);
        out.yaw_deg = a.yaw_deg.zip(b.yaw_deg).map(|(x, y)| {
            let turn = (y - x + 180.0).rem_euclid(360.0) - 180.0;
            (x + f * turn + 180.0).rem_euclid(360.0) - 180.0
        });
        out.hfov_deg = lerp(a.hfov_deg, b.hfov_deg);
        out.zoom = lerp(a.zoom, b.zoom);
        out
    }
}

/// Every camera's pose, one record on the socket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraPoses {
    pub v: u16,
    pub cameras: Vec<CameraPose>,
}

/// A record that does not decode.
#[derive(Debug, Error)]
pub enum CameraPoseError {
    #[error("camera pose record does not decode: {0}")]
    Decode(#[from] rmp_serde::decode::Error),
    #[error("camera pose version {0} is not {CAMERA_POSE_VERSION}")]
    Version(u16),
}

impl CameraPoses {
    pub fn new(cameras: Vec<CameraPose>) -> Self {
        Self {
            v: CAMERA_POSE_VERSION,
            cameras,
        }
    }

    /// Encode as a msgpack map (no length prefix).
    pub fn to_msgpack(&self) -> Result<Vec<u8>, rmp_serde::encode::Error> {
        rmp_serde::to_vec_named(self)
    }

    /// Decode a record, refusing another version.
    pub fn from_msgpack(bytes: &[u8]) -> Result<Self, CameraPoseError> {
        let out: Self = rmp_serde::from_slice(bytes)?;
        if out.v != CAMERA_POSE_VERSION {
            return Err(CameraPoseError::Version(out.v));
        }
        Ok(out)
    }
}

/// The socket the router broadcasts on, under the run directory.
pub fn socket_path() -> PathBuf {
    crate::paths::camera_pose_sock()
}

/// Each camera's poses over the last [`HISTORY_NS`].
#[derive(Debug, Clone, Default)]
pub struct PoseHistory {
    cameras: HashMap<String, VecDeque<CameraPose>>,
}

impl PoseHistory {
    /// Add one camera's pose. One not newer than the camera's last is
    /// dropped.
    pub fn push(&mut self, pose: CameraPose) {
        if !self.cameras.contains_key(&pose.camera_id) {
            self.cameras
                .insert(pose.camera_id.clone(), VecDeque::with_capacity(64));
        }
        let Some(h) = self.cameras.get_mut(&pose.camera_id) else {
            return;
        };
        if h.back().is_some_and(|last| last.stamp_ns >= pose.stamp_ns) {
            return;
        }
        let newest = pose.stamp_ns;
        h.push_back(pose);
        while h.front().is_some_and(|p| p.stamp_ns + HISTORY_NS < newest) {
            h.pop_front();
        }
    }

    /// Add every camera of one record, and forget the cameras it no longer
    /// lists.
    pub fn push_all(&mut self, poses: CameraPoses) {
        self.cameras
            .retain(|id, _| poses.cameras.iter().any(|p| p.camera_id == *id));
        for p in poses.cameras {
            self.push(p);
        }
    }

    /// `camera_id`'s pose at `at_ns`, interpolated between the two around it.
    /// Past the newest it stands still, before the oldest there is none, and
    /// neither a gap nor a hold may be longer than [`GIMBAL_MAX_GAP_NS`]
    /// ([`FIXED_MAX_GAP_NS`] for a camera no gimbal carries).
    pub fn at(&self, camera_id: &str, at_ns: u64) -> Option<CameraPose> {
        let h = self.cameras.get(camera_id)?;
        let max_gap = |p: &CameraPose| {
            if p.gimbal {
                GIMBAL_MAX_GAP_NS
            } else {
                FIXED_MAX_GAP_NS
            }
        };
        let i = h.partition_point(|p| p.stamp_ns <= at_ns);
        let before = h.get(i.checked_sub(1)?)?;
        let Some(after) = h.get(i) else {
            return (at_ns - before.stamp_ns <= max_gap(before)).then(|| CameraPose {
                stamp_ns: at_ns,
                ..before.clone()
            });
        };
        let span = after.stamp_ns - before.stamp_ns;
        if span > max_gap(before).min(max_gap(after)) {
            return None;
        }
        let f = (at_ns - before.stamp_ns) as f64 / span as f64;
        Some(CameraPose::between(before, after, f as f32, at_ns))
    }
}

/// The rotation taking body (FRD) vectors into local NED for a vehicle at
/// `[roll, pitch, yaw]`, radians.
fn body_to_ned([r, p, y]: [f64; 3]) -> Mat3 {
    mul(&mul(&rz(y), &ry(p)), &rx(r))
}

fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

fn rx(a: f64) -> Mat3 {
    let (s, c) = a.sin_cos();
    [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
}

fn ry(a: f64) -> Mat3 {
    let (s, c) = a.sin_cos();
    [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]]
}

fn rz(a: f64) -> Mat3 {
    let (s, c) = a.sin_cos();
    [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
}

#[path = "camera_pose_feed.rs"]
mod feed;
pub use feed::PoseFeed;

#[cfg(test)]
#[path = "camera_pose_tests.rs"]
mod tests;
