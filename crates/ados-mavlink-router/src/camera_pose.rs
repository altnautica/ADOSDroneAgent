//! Where each camera points and how wide it sees, published as
//! `camera.pose.v1` ([`ados_protocol::camera_pose`]) on `camera-pose.sock`.
//!
//! The [`Resolver`] joins three things:
//!
//! * the `cameras[]` roster: each camera's field of view and mount pitch, both
//!   needed for it to be calibrated;
//! * the gimbal's attitude, which carries the **primary** camera:
//!   `GIMBAL_DEVICE_ATTITUDE_STATUS` from the flight controller, the same from
//!   a gimbal component when the flight controller sends none (a pod a plugin
//!   drives), or `MOUNT_ORIENTATION` from a flight controller that sends only
//!   that;
//! * the primary camera's zoom, from a camera component:
//!   `CAMERA_FOV_STATUS` (its horizontal field of view now) or
//!   `NAMED_VALUE_FLOAT` named [`ZOOM_VALUE_NAME`] (its zoom factor). The
//!   flight controller's own `CAMERA_FOV_STATUS` repeats a parameter and does
//!   not follow the zoom, so it is not taken.
//!
//! Once a gimbal or a zoom has reported, its silence makes the value unknown:
//! the camera is somewhere, not back on its mount. Every record is stamped
//! with the host receive time of the attitude it carries.
//!
//! The flight controller's frames come from the router's fan-out, a plugin's
//! from the client writes ([`FcConnection::subscribe_client_writes`]).

#[cfg(unix)]
mod task;

use ados_config::camera_optics::CameraOptics;
use ados_protocol::camera_pose::{CameraPose, CameraPoses, YawFrame};
use ados_protocol::mavlink::ardupilotmega::MavMessage;

use crate::state::{quat_pitch_yaw_deg, yaw_in_earth_frame};

#[cfg(unix)]
pub use task::spawn;

/// The `NAMED_VALUE_FLOAT` a camera component reports its zoom factor in.
pub const ZOOM_VALUE_NAME: &str = "ZOOM";

/// A gimbal silent this long points somewhere unknown. Its attitude is asked
/// for at 10 Hz.
pub const GIMBAL_SILENT_NS: u64 = 1_000_000_000;

/// A zoom silent this long is unknown. A camera reports it at about 1 Hz.
pub const ZOOM_SILENT_NS: u64 = 5_000_000_000;

/// `MAV_COMP_ID_AUTOPILOT1`.
const AUTOPILOT: u8 = 1;

/// `MAV_COMP_ID_GIMBAL`, `MAV_COMP_ID_GIMBAL2` to `MAV_COMP_ID_GIMBAL6`.
fn is_gimbal(component: u8) -> bool {
    matches!(component, 154 | 171..=175)
}

/// `MAV_COMP_ID_CAMERA` to `MAV_COMP_ID_CAMERA6`.
fn is_camera(component: u8) -> bool {
    matches!(component, 100..=105)
}

/// Which report of the gimbal's attitude stands, best last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Mount,
    GimbalComponent,
    Autopilot,
}

#[derive(Debug, Clone, Copy)]
struct GimbalAttitude {
    source: Source,
    pitch_deg: f32,
    yaw_deg: f32,
    yaw_frame: YawFrame,
    rx_ns: u64,
}

/// What a camera component said about its zoom.
#[derive(Debug, Clone, Copy)]
enum Zoom {
    Factor(f32),
    Hfov(f32),
}

/// Joins the roster, the gimbal and the zoom into every camera's pose.
#[derive(Debug, Default)]
pub struct Resolver {
    cameras: Vec<CameraOptics>,
    gimbal: Option<GimbalAttitude>,
    zoom: Option<(Zoom, u64)>,
}

impl Resolver {
    pub fn set_cameras(&mut self, cameras: Vec<CameraOptics>) {
        self.cameras = cameras;
    }

    /// Take one message `component` sent, received at `rx_ns`. Returns whether
    /// it changed a pose.
    pub fn on_message(&mut self, rx_ns: u64, component: u8, msg: &MavMessage) -> bool {
        match msg {
            MavMessage::GIMBAL_DEVICE_ATTITUDE_STATUS(m) => {
                let source = match component {
                    AUTOPILOT => Source::Autopilot,
                    c if is_gimbal(c) => Source::GimbalComponent,
                    _ => return false,
                };
                let (pitch, yaw) = quat_pitch_yaw_deg(m.q);
                self.take_gimbal(GimbalAttitude {
                    source,
                    pitch_deg: pitch as f32,
                    yaw_deg: yaw as f32,
                    yaw_frame: if yaw_in_earth_frame(u32::from(m.flags.bits())) {
                        YawFrame::Earth
                    } else {
                        YawFrame::Vehicle
                    },
                    rx_ns,
                })
            }
            #[allow(deprecated)]
            MavMessage::MOUNT_ORIENTATION(m) if component == AUTOPILOT => {
                self.take_gimbal(GimbalAttitude {
                    source: Source::Mount,
                    pitch_deg: m.pitch,
                    yaw_deg: m.yaw,
                    yaw_frame: YawFrame::Vehicle,
                    rx_ns,
                })
            }
            MavMessage::CAMERA_FOV_STATUS(m) if is_camera(component) => {
                self.take_zoom(Zoom::Hfov(m.hfov), rx_ns)
            }
            MavMessage::NAMED_VALUE_FLOAT(m)
                if is_camera(component) && name_is(&m.name[..], ZOOM_VALUE_NAME) =>
            {
                self.take_zoom(Zoom::Factor(m.value), rx_ns)
            }
            _ => false,
        }
    }

    /// Take an attitude unless a better source is reporting.
    fn take_gimbal(&mut self, new: GimbalAttitude) -> bool {
        if !(new.pitch_deg.is_finite() && new.yaw_deg.is_finite()) {
            return false;
        }
        let outranked = self.gimbal.is_some_and(|held| {
            held.source > new.source && new.rx_ns.saturating_sub(held.rx_ns) <= GIMBAL_SILENT_NS
        });
        if !outranked {
            self.gimbal = Some(new);
        }
        !outranked
    }

    fn take_zoom(&mut self, zoom: Zoom, rx_ns: u64) -> bool {
        let usable = match zoom {
            Zoom::Factor(f) => f.is_finite() && f >= 1.0,
            Zoom::Hfov(h) => h.is_finite() && h > 0.0 && h < 179.0,
        };
        if usable {
            self.zoom = Some((zoom, rx_ns));
        }
        usable
    }

    /// Every camera's pose at `now_ns`.
    pub fn poses(&self, now_ns: u64) -> CameraPoses {
        CameraPoses::new(self.cameras.iter().map(|c| self.pose(c, now_ns)).collect())
    }

    fn pose(&self, c: &CameraOptics, now_ns: u64) -> CameraPose {
        let age = |at: u64| now_ns.saturating_sub(at);
        let gimbal = self.gimbal.filter(|_| c.primary);
        let live = gimbal.filter(|g| age(g.rx_ns) <= GIMBAL_SILENT_NS);
        let (pitch_deg, yaw_deg) = match (gimbal, live) {
            (None, _) => (c.mount_pitch_deg, Some(0.0)),
            (Some(_), live) => (live.map(|g| g.pitch_deg), live.map(|g| g.yaw_deg)),
        };
        let (hfov_deg, zoom) = match self.zoom.filter(|_| c.primary) {
            None => (c.fov_deg, Some(1.0)),
            Some((_, at)) if age(at) > ZOOM_SILENT_NS => (None, None),
            Some((z, _)) => zoomed(c.fov_deg, z),
        };
        CameraPose {
            camera_id: c.id.clone(),
            stamp_ns: live.map_or(now_ns, |g| g.rx_ns),
            calibrated: c.calibrated(),
            gimbal: gimbal.is_some(),
            stabilised: gimbal.is_some(),
            yaw_frame: gimbal.map_or(YawFrame::Vehicle, |g| g.yaw_frame),
            pitch_deg,
            yaw_deg,
            hfov_deg,
            zoom,
        }
    }
}

/// The field of view and the zoom factor of a lens `wide` degrees across with
/// no zoom: the image plane widens with the tangent of half the angle.
fn zoomed(wide: Option<f32>, zoom: Zoom) -> (Option<f32>, Option<f32>) {
    let half = |deg: f32| (deg.to_radians() / 2.0).tan();
    match zoom {
        Zoom::Factor(f) => (
            wide.map(|w| (2.0 * (half(w) / f).atan()).to_degrees()),
            Some(f),
        ),
        Zoom::Hfov(h) => (Some(h), wide.map(|w| half(w) / half(h))),
    }
}

/// Whether a fixed-width MAVLink name field holds `want`.
fn name_is(raw: &[u8], want: &str) -> bool {
    raw.split(|b| *b == 0).next() == Some(want.as_bytes())
}

#[cfg(test)]
mod tests;
