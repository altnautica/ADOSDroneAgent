//! Pinhole projection of local-NED points into a camera image.
//!
//! Where the camera points, how wide it sees and the chain that turns it into
//! NED are its [`CameraPose`]'s, the one the vision engine and the pilot use.
//! `fx = (w/2)/tan(hfov/2)`, `fy = fx`, principal point at the centre, no
//! distortion. Points closer than [`NEAR_M`] in front of the camera do not
//! project; segments are clipped there.

use ados_protocol::camera_pose::{CameraPose, Mat3};

/// The near clip distance along the camera axis, metres.
pub const NEAR_M: f64 = 0.5;

/// The vehicle pose: local NED position and attitude in radians.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub ned: [f64; 3],
    pub roll: f64,
    pub pitch: f64,
    pub yaw: f64,
}

/// One camera's image: its frame size and where it points.
#[derive(Debug, Clone, PartialEq)]
pub struct Camera {
    pub w: f64,
    pub h: f64,
    pub pose: CameraPose,
}

/// A camera placed in the world: everything a projection needs.
#[derive(Debug, Clone, Copy)]
pub struct View {
    origin: [f64; 3],
    /// Camera to NED.
    r: Mat3,
    w: f64,
    h: f64,
    f: f64,
}

/// A point in the camera frame: `x` forward, `y` right, `z` down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CamPoint {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl View {
    /// `cam` on a vehicle at `pose`; `None` when where it points or how wide it
    /// sees is not known.
    pub fn new(cam: &Camera, pose: &Pose) -> Option<Self> {
        let r = cam.pose.camera_to_ned([pose.roll, pose.pitch, pose.yaw])?;
        let hfov = f64::from(cam.pose.hfov_deg?).to_radians();
        Some(Self {
            origin: pose.ned,
            r,
            w: cam.w,
            h: cam.h,
            f: (cam.w / 2.0) / (hfov / 2.0).tan(),
        })
    }

    /// `p` (local NED) in the camera frame.
    pub fn to_cam(&self, p: [f64; 3]) -> CamPoint {
        let d = [
            p[0] - self.origin[0],
            p[1] - self.origin[1],
            p[2] - self.origin[2],
        ];
        // R^T · d
        let c = |j: usize| (0..3).map(|i| self.r[i][j] * d[i]).sum::<f64>();
        CamPoint {
            x: c(0),
            y: c(1),
            z: c(2),
        }
    }

    /// Normalised image coordinates (0..1, y down) of a camera-frame point in
    /// front of the near plane; may fall outside 0..1 when off-frame.
    pub fn image(&self, c: CamPoint) -> Option<[f64; 2]> {
        if c.x < NEAR_M {
            return None;
        }
        let u = self.w / 2.0 + self.f * c.y / c.x;
        let v = self.h / 2.0 + self.f * c.z / c.x;
        Some([u / self.w, v / self.h])
    }

    /// [`Self::image`] of a NED point.
    pub fn project(&self, p: [f64; 3]) -> Option<[f64; 2]> {
        self.image(self.to_cam(p))
    }

    /// A NED segment clipped at the near plane and projected; `None` when it
    /// lies wholly behind it.
    pub fn segment(&self, a: [f64; 3], b: [f64; 3]) -> Option<[[f64; 2]; 2]> {
        let (mut ca, mut cb) = (self.to_cam(a), self.to_cam(b));
        if ca.x < NEAR_M && cb.x < NEAR_M {
            return None;
        }
        let clip = |p: CamPoint, q: CamPoint| {
            let t = (NEAR_M - p.x) / (q.x - p.x);
            CamPoint {
                x: NEAR_M,
                y: p.y + t * (q.y - p.y),
                z: p.z + t * (q.z - p.z),
            }
        };
        if ca.x < NEAR_M {
            ca = clip(ca, cb);
        } else if cb.x < NEAR_M {
            cb = clip(cb, ca);
        }
        Some([self.image(ca)?, self.image(cb)?])
    }

    /// The on-screen direction toward a camera-frame point, in screen radians
    /// (0 = +x, increasing clockwise because image y grows downward).
    pub fn screen_angle(c: CamPoint) -> f64 {
        if c.y.abs() < 1e-9 && c.z.abs() < 1e-9 {
            std::f64::consts::FRAC_PI_2
        } else {
            c.z.atan2(c.y)
        }
    }
}

/// Whether a normalised point is inside the frame.
pub fn on_frame(p: [f64; 2]) -> bool {
    (0.0..=1.0).contains(&p[0]) && (0.0..=1.0).contains(&p[1])
}

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
