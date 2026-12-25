//! A camera's pinhole model against the vehicle's body, enough to put a
//! body-frame point in its image and to cast a ray from an image point back
//! into the body.
//!
//! The body frame is FRD (x forward, y right, z down). Where the camera points
//! and how wide it sees come from its [`CameraPose`] at the frame's exposure
//! ([`CameraGeometry::of`]): a camera fixed to the airframe keeps one place in
//! the body frame, one on a stabilised gimbal moves in it as the vehicle turns.
//! There is no default: with no usable pose there is no geometry, and nothing
//! is ranged on the camera. Image coordinates are normalised, `0..1` across the
//! width and the height, y down; pixels are square.

use std::collections::HashMap;

use ados_config::camera_optics::camera_optics;
use ados_protocol::camera_pose::{CameraPose, YawFrame};

use super::feed::Attitude;

/// The narrowest and widest field of view projected, degrees: a 30x zoom of a
/// wide lens is about 3 degrees across.
const HFOV_RANGE_DEG: (f32, f32) = (0.5, 170.0);

/// Half the frame's width at unit depth, for a lens `hfov_deg` across.
pub fn half_width(hfov_deg: f32) -> f32 {
    let (lo, hi) = HFOV_RANGE_DEG;
    (hfov_deg.clamp(lo, hi).to_radians() / 2.0).tan()
}

/// One camera's projection against the vehicle at one instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraGeometry {
    /// Horizontal field of view, degrees.
    pub hfov_deg: f32,
    /// The camera's forward, right and down axes in the body frame.
    axes: [[f32; 3]; 3],
}

impl CameraGeometry {
    /// A camera fixed to the airframe, looking `pitch_down_deg` below the nose
    /// (90 is a belly camera).
    pub fn fixed(hfov_deg: f32, pitch_down_deg: f32) -> Self {
        let (s, c) = pitch_down_deg.to_radians().sin_cos();
        Self {
            hfov_deg,
            axes: [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]],
        }
    }

    /// The camera at `pose` on a vehicle at `attitude`. `None` when the pose is
    /// not usable (an uncalibrated camera, a silent gimbal), or when the camera
    /// does not turn with the body and the vehicle's attitude is not known.
    pub fn of(pose: &CameraPose, attitude: Option<&Attitude>) -> Option<Self> {
        let hfov_deg = pose.hfov_deg?;
        let body_fixed = !pose.stabilised && pose.yaw_frame == YawFrame::Vehicle;
        let at = match attitude {
            // Its place in the body is the same at any attitude.
            _ if body_fixed => Attitude::default(),
            Some(a) => *a,
            None => return None,
        };
        let r = pose.camera_to_ned([at.roll, at.pitch, at.yaw].map(f64::from))?;
        let to_ned = body_to_ned(&at);
        let axis = |j: usize| mat_t_vec(&to_ned, [0, 1, 2].map(|i| r[i][j] as f32));
        Some(Self {
            hfov_deg,
            axes: [axis(0), axis(1), axis(2)],
        })
    }

    /// The optical axis below the nose, degrees (positive looks down).
    pub fn pitch_down_deg(&self) -> f32 {
        let f = self.axes[0];
        f[2].atan2(f[0].hypot(f[1])).to_degrees()
    }
}

/// A camera's projection resolved for one frame aspect.
#[derive(Debug, Clone, Copy)]
pub struct Projector {
    /// Focal length in widths and in heights.
    fx: f32,
    fy: f32,
    /// The camera's forward, right and down axes in the body frame.
    fwd: [f32; 3],
    right: [f32; 3],
    down: [f32; 3],
}

impl CameraGeometry {
    /// The projector for frames `aspect` = width / height.
    pub fn projector(&self, aspect: f32) -> Projector {
        let fx = 0.5 / half_width(self.hfov_deg);
        let [fwd, right, down] = self.axes;
        Projector {
            fx,
            fy: fx * aspect.max(0.1),
            fwd,
            right,
            down,
        }
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Projector {
    /// The depth of a body point along the optical axis, and where it lands
    /// in the image. `None` behind the camera.
    pub fn project(&self, p: [f32; 3]) -> Option<(f32, f32, f32)> {
        let z = dot(p, self.fwd);
        if z <= 1e-3 {
            return None;
        }
        let u = 0.5 + self.fx * dot(p, self.right) / z;
        let v = 0.5 + self.fy * dot(p, self.down) / z;
        Some((z, u, v))
    }

    /// The body-frame ray through image point `(u, v)`, scaled so its
    /// optical-axis component is 1: the point at optical depth `z` is
    /// `z * ray`.
    pub fn ray(&self, u: f32, v: f32) -> [f32; 3] {
        let x = (u - 0.5) / self.fx;
        let y = (v - 0.5) / self.fy;
        [
            self.fwd[0] + x * self.right[0] + y * self.down[0],
            self.fwd[1] + x * self.right[1] + y * self.down[1],
            self.fwd[2] + x * self.right[2] + y * self.down[2],
        ]
    }

    /// The line of sight through image point `(u, v)` in the local NED
    /// frame at vehicle attitude `at`, scaled like [`Self::ray`]: its
    /// optical-axis component is 1.
    pub fn ray_ned(&self, u: f32, v: f32, at: &Attitude) -> [f32; 3] {
        mat_vec(&body_to_ned(at), self.ray(u, v))
    }

    /// Where the line of sight through image point `(u, v)` of this camera, on
    /// a vehicle at `from`, lands in the image of `then`, the same camera on the
    /// vehicle at `to`: the image shift of a pure turn of the vehicle, and of a
    /// gimbal. The vehicle's own travel between the two is left out, which holds
    /// for a subject several metres away seen across a few hundred milliseconds.
    /// `None` when the line of sight ends up behind the camera.
    pub fn turned(
        &self,
        u: f32,
        v: f32,
        from: &Attitude,
        then: &Projector,
        to: &Attitude,
    ) -> Option<(f32, f32)> {
        let body = mat_t_vec(&body_to_ned(to), self.ray_ned(u, v, from));
        then.project(body).map(|(_, u, v)| (u, v))
    }
}

/// The rotation taking body (FRD) vectors into the local NED frame, for a
/// MAVLink attitude (yaw, then pitch, then roll).
fn body_to_ned(a: &Attitude) -> [[f32; 3]; 3] {
    let (sr, cr) = a.roll.sin_cos();
    let (sp, cp) = a.pitch.sin_cos();
    let (sy, cy) = a.yaw.sin_cos();
    [
        [cp * cy, sr * sp * cy - cr * sy, cr * sp * cy + sr * sy],
        [cp * sy, sr * sp * sy + cr * cy, cr * sp * sy - sr * cy],
        [-sp, sr * cp, cr * cp],
    ]
}

fn mat_vec(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [dot(m[0], v), dot(m[1], v), dot(m[2], v)]
}

fn mat_t_vec(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    let col = |j: usize| [m[0][j], m[1][j], m[2][j]];
    [dot(col(0), v), dot(col(1), v), dot(col(2), v)]
}

/// A camera's optics as its `cameras[]` entry states them, stamped on its
/// frames: `fov_deg` (horizontal field of view with no zoom, degrees) and
/// `mount_pitch_deg` (degrees, negative looking down). `None` where the entry
/// leaves one out or gives a value no camera can have.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CameraMount {
    pub fov_deg: Option<f32>,
    pub mount_pitch_deg: Option<f32>,
}

/// Every camera's mount, by id, from the agent config's `cameras[]` entries
/// ([`ados_config::camera_optics`]): the tap camera (`main`) is the primary one.
pub fn mounts_from_config(text: &str) -> HashMap<String, CameraMount> {
    camera_optics(text)
        .into_iter()
        .map(|c| {
            let mount = CameraMount {
                fov_deg: c.fov_deg,
                mount_pitch_deg: c.mount_pitch_deg,
            };
            (c.id, mount)
        })
        .collect()
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;
