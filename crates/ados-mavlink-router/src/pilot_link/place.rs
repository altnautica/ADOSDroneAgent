//! Turning a client's position target, in whichever MAVLink coordinate frame
//! it names, into the FC's local NED frame.

use std::time::Duration;

use ados_protocol::geo::LocalTangent;
use ados_protocol::mavlink::ardupilotmega::MavFrame;

use super::Redirect;
use crate::state::VehicleState;

/// The oldest position or attitude a target is placed from.
const FRESH: Duration = Duration::from_secs(1);

/// The vehicle's last global fix.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlobalRef {
    pub lat: f64,
    pub lon: f64,
    /// Altitude above home, metres.
    pub alt_rel: f64,
    /// Altitude above mean sea level at the same moment, metres.
    pub alt_msl: f64,
}

/// Where the vehicle is now. Each part is `None` while it is unknown or
/// stale, and a target that needs it is then not placed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VehicleRef {
    /// Local NED position, metres.
    pub local: Option<[f64; 3]>,
    /// Heading, radians from north.
    pub yaw: Option<f64>,
    pub global: Option<GlobalRef>,
}

impl VehicleRef {
    /// The fresh parts of the router's vehicle state.
    pub fn of(st: &VehicleState) -> Self {
        let fresh = |at: Option<std::time::Instant>| at.is_some_and(|t| st.clock.since(t) < FRESH);
        Self {
            local: st
                .local_ned
                .filter(|_| fresh(st.local_at))
                .map(|p| [p[0], p[1], p[2]]),
            yaw: fresh(st.attitude_at).then_some(st.yaw),
            global: (fresh(st.position_at) && (st.lat != 0.0 || st.lon != 0.0)).then_some(
                GlobalRef {
                    lat: st.lat,
                    lon: st.lon,
                    alt_rel: st.alt_rel,
                    alt_msl: st.alt_msl,
                },
            ),
        }
    }

    /// Place a `SET_POSITION_TARGET_LOCAL_NED` target. `BODY_NED` and
    /// `BODY_OFFSET_NED` are both offsets from the vehicle along its heading,
    /// with the yaw relative to it, as ArduPilot reads them. `None` for a
    /// frame that is not placed.
    #[allow(deprecated)] // the offset and body frames are what clients send
    pub(super) fn local_target(
        &self,
        frame: MavFrame,
        p: [f32; 3],
        yaw: Option<f32>,
    ) -> Option<Redirect> {
        let p = p.map(f64::from);
        let (offset, yaw) = match frame {
            MavFrame::MAV_FRAME_LOCAL_NED => return finite(p, yaw),
            MavFrame::MAV_FRAME_LOCAL_OFFSET_NED => (p, yaw),
            MavFrame::MAV_FRAME_BODY_NED | MavFrame::MAV_FRAME_BODY_OFFSET_NED => {
                let heading = self.yaw?;
                let (s, c) = heading.sin_cos();
                let turned = yaw.map(|y| wrap_pi(heading + f64::from(y)) as f32);
                ([p[0] * c - p[1] * s, p[0] * s + p[1] * c, p[2]], turned)
            }
            _ => return None,
        };
        finite(add(self.local?, offset), yaw)
    }

    /// Place a global target on ArduPilot's own earth model, so it is where
    /// the FC would place the same fix. `alt` is above sea level or above home
    /// as `frame` says. `None` for a frame that is not placed: a height above
    /// terrain is unknown here.
    #[allow(deprecated)] // the `_INT` frames are what clients send
    pub(super) fn global_target(
        &self,
        frame: MavFrame,
        [lat, lon, alt]: [f64; 3],
        yaw: Option<f32>,
    ) -> Option<Redirect> {
        let g = self.global?;
        let alt_rel = match frame {
            // The two altitudes of one fix differ by home's height above sea
            // level.
            MavFrame::MAV_FRAME_GLOBAL | MavFrame::MAV_FRAME_GLOBAL_INT => {
                alt - (g.alt_msl - g.alt_rel)
            }
            MavFrame::MAV_FRAME_GLOBAL_RELATIVE_ALT
            | MavFrame::MAV_FRAME_GLOBAL_RELATIVE_ALT_INT => alt,
            _ => return None,
        };
        let d = LocalTangent::new(g.lat, g.lon, g.alt_rel).to_ned(lat, lon, alt_rel);
        finite(add(self.local?, d), yaw)
    }
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn finite(p: [f64; 3], yaw: Option<f32>) -> Option<Redirect> {
    p.iter()
        .all(|v| v.is_finite())
        .then(|| (p.map(|v| v as f32), yaw.filter(|y| y.is_finite())))
}

/// `a` in (-π, π].
fn wrap_pi(a: f64) -> f64 {
    let t = a.rem_euclid(std::f64::consts::TAU);
    if t > std::f64::consts::PI {
        t - std::f64::consts::TAU
    } else {
        t
    }
}
