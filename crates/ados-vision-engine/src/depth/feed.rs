//! The ranging the depth fit and the landing-zone search use: the planar
//! LiDAR scan, the downward rangefinder and the vehicle attitude.
//!
//! - The scan is the Navigation extension's `plugin.navigation.scan`
//!   topic (body FRD, one nearest horizontal range per bin, clockwise from the
//!   nose), read off the plugin host's event export socket. Only events the
//!   host stamped as published by that extension are taken.
//! - The rangefinder is the flight controller's `DISTANCE_SENSOR` facing down
//!   (`MAV_SENSOR_ROTATION_PITCH_270`), and the attitude its `ATTITUDE`, both
//!   read off the MAVLink broadcast socket.
//!
//! The scan and the rangefinder keep only the latest value with its arrival
//! time on the engine's monotonic clock; [`RangeFeed::snapshot`] hands out
//! what is fresh. The attitude and the local position (`LOCAL_POSITION_NED`)
//! keep a few seconds of samples on the flight controller's own clock
//! (`time_boot_ms`), so the tracker can ask how the vehicle was turned, and
//! the subject estimate where it was, when a given frame was exposed
//! ([`RangeFeed::attitude_at`], [`RangeFeed::position_at`]). A missing socket
//! is normal (no plugin host, no flight controller yet): the reader retries
//! quietly, the depth layer runs unscaled and the tracker does without the
//! camera's turn.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ados_protocol::mavlink::ardupilotmega::MavSensorOrientation;
use ados_protocol::mavlink::{parse_any, MavMessage};
use serde::Deserialize;

mod history;
mod readers;

use history::{locate, push_sample, Sample, ATTITUDE_MAX_HOLD_MS};
pub use history::{FrameTime, ATTITUDE_HISTORY_MS};
pub use readers::{default_events_socket, run_export_reader, run_mavlink_reader, ExportSink};

/// The topic the planar scan arrives on, and the only publisher trusted for it.
pub const SCAN_TOPIC: &str = "plugin.navigation.scan";
pub const SCAN_PUBLISHER: &str = "com.altnautica.navigation";

/// A value older than this is not used, milliseconds.
pub const MAX_AGE_MS: u64 = 500;

/// `MAV_COMP_ID_AUTOPILOT1`.
const AUTOPILOT_COMPONENT: u8 = 1;

/// One planar scan in the body frame.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Scan {
    /// Bin 0's azimuth, radians, clockwise from the nose.
    pub angle_start_rad: f32,
    pub angle_increment_rad: f32,
    /// Nearest horizontal range per bin, metres; `0` is no return.
    pub ranges_m: Vec<f32>,
}

/// The fresh ranging at one instant.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ranging {
    pub scan: Option<Scan>,
    /// Downward rangefinder distance, metres.
    pub down_m: Option<f32>,
    /// Roll and pitch, radians.
    pub attitude: Option<(f32, f32)>,
}

/// The vehicle's attitude, radians: MAVLink `ATTITUDE`, the body frame (FRD)
/// in the local NED frame, yaw then pitch then roll.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Attitude {
    pub roll: f32,
    pub pitch: f32,
    pub yaw: f32,
}

/// The flight controller's home (`HOME_POSITION`): where it is on the globe
/// and in the local NED frame, which ties a geodetic fix to that frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Home {
    pub lat_deg: f64,
    pub lon_deg: f64,
    /// Above mean sea level, metres.
    pub alt_m: f64,
    /// Home in the local NED frame, metres.
    pub local_ned: [f32; 3],
}

#[derive(Debug, Default)]
struct Latest {
    scan: Option<(Arc<Scan>, u64)>,
    down: Option<(f32, u64)>,
    attitudes: VecDeque<Sample<Attitude>>,
    positions: VecDeque<Sample<[f32; 3]>>,
    home: Option<Home>,
}

/// The latest ranging, shared by the readers and the depth runs.
#[derive(Debug, Default)]
pub struct RangeFeed {
    latest: Mutex<Latest>,
}

impl RangeFeed {
    fn with<T>(&self, f: impl FnOnce(&mut Latest) -> T) -> T {
        f(&mut self.latest.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn set_scan(&self, scan: Scan, at_ms: u64) {
        self.with(|l| l.scan = Some((Arc::new(scan), at_ms)));
    }

    pub fn set_down(&self, metres: f32, at_ms: u64) {
        self.with(|l| l.down = Some((metres, at_ms)));
    }

    pub fn set_home(&self, home: Home) {
        self.with(|l| l.home = Some(home));
    }

    /// The flight controller's latest home, if it has reported one.
    pub fn home(&self) -> Option<Home> {
        self.with(|l| l.home)
    }

    /// One `ATTITUDE` sample: the flight controller's `time_boot_ms`, and its
    /// arrival on the engine's clock (see [`push_sample`]).
    pub fn push_attitude(&self, fc_ms: u64, attitude: Attitude, rx_ms: u64) {
        self.with(|l| {
            push_sample(
                &mut l.attitudes,
                Sample {
                    fc_ms,
                    rx_ms,
                    value: attitude,
                },
            )
        });
    }

    /// One `LOCAL_POSITION_NED` sample (north, east, down metres), stamped
    /// like [`Self::push_attitude`].
    pub fn push_position(&self, fc_ms: u64, ned: [f32; 3], rx_ms: u64) {
        self.with(|l| {
            push_sample(
                &mut l.positions,
                Sample {
                    fc_ms,
                    rx_ms,
                    value: ned,
                },
            )
        });
    }

    /// The attitude when a frame was exposed at `at`, interpolated between
    /// the two samples around it; `None` when the history does not cover
    /// that instant (see [`locate`]).
    pub fn attitude_at(&self, at: FrameTime) -> Option<Attitude> {
        self.with(|l| {
            let (a, b, f) = locate(&l.attitudes, at)?;
            let lerp = |x: f32, y: f32| x + f * (y - x);
            let dyaw = (b.yaw - a.yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            Some(Attitude {
                roll: lerp(a.roll, b.roll),
                pitch: lerp(a.pitch, b.pitch),
                yaw: a.yaw + f * dyaw,
            })
        })
    }

    /// When, on the engine's monotonic clock (ms), this host heard the vehicle
    /// be where it was at `at`: how a frame stamped by the flight controller's
    /// clock is matched to what this host stamped on arrival, whatever pace the
    /// two clocks keep. `None` when the attitude history does not cover it.
    pub fn received_at(&self, at: FrameTime) -> Option<f64> {
        let fc = match at {
            FrameTime::Host(ms) => return Some(ms),
            FrameTime::FlightController(ms) => ms,
        };
        self.with(|l| {
            let i = l.attitudes.partition_point(|x| (x.fc_ms as f64) <= fc);
            let a = l.attitudes.get(i.checked_sub(1)?)?;
            let past = fc - a.fc_ms as f64;
            let Some(b) = l.attitudes.get(i) else {
                return (past <= ATTITUDE_MAX_HOLD_MS).then_some(a.rx_ms as f64 + past);
            };
            let span = (b.fc_ms - a.fc_ms) as f64;
            let heard = b.rx_ms.saturating_sub(a.rx_ms) as f64;
            Some(a.rx_ms as f64 + heard * past / span)
        })
    }

    /// The vehicle's local NED position when a frame was exposed at `at`,
    /// interpolated like [`Self::attitude_at`].
    pub fn position_at(&self, at: FrameTime) -> Option<[f32; 3]> {
        self.with(|l| {
            let (a, b, f) = locate(&l.positions, at)?;
            Some([0, 1, 2].map(|i| a[i] + f * (b[i] - a[i])))
        })
    }

    /// What is at most [`MAX_AGE_MS`] old at `now_ms`.
    pub fn snapshot(&self, now_ms: u64) -> Ranging {
        let fresh = |at: u64| now_ms.saturating_sub(at) <= MAX_AGE_MS;
        self.with(|l| Ranging {
            scan: l
                .scan
                .as_ref()
                .filter(|(_, at)| fresh(*at))
                .map(|(s, _)| Scan::clone(s)),
            down_m: l.down.filter(|(_, at)| fresh(*at)).map(|(d, _)| d),
            attitude: l
                .attitudes
                .back()
                .filter(|a| fresh(a.rx_ms))
                .map(|a| (a.value.roll, a.value.pitch)),
        })
    }

    /// Apply one export event line. Returns whether it was a usable scan.
    pub fn apply_event_line(&self, line: &[u8], at_ms: u64) -> bool {
        #[derive(Deserialize)]
        struct Event {
            topic: Option<String>,
            publisher: Option<String>,
            payload: Option<serde_json::Value>,
        }
        let Ok(ev) = serde_json::from_slice::<Event>(line) else {
            return false;
        };
        if ev.topic.as_deref() != Some(SCAN_TOPIC)
            || ev.publisher.as_deref() != Some(SCAN_PUBLISHER)
        {
            return false;
        }
        let Some(payload) = ev.payload else {
            return false;
        };
        if payload.get("frame").and_then(|f| f.as_str()) != Some("body_frd") {
            return false;
        }
        match serde_json::from_value::<Scan>(payload) {
            Ok(scan) if !scan.ranges_m.is_empty() && scan.angle_increment_rad.is_finite() => {
                self.set_scan(scan, at_ms);
                true
            }
            _ => false,
        }
    }

    /// Apply one raw MAVLink frame. Returns whether it updated the feed. The
    /// attitude and the position are taken from the autopilot component
    /// only: another component's `ATTITUDE` (a gimbal, a companion
    /// estimator) runs on its own clock and describes something else.
    pub fn apply_mavlink(&self, frame: &[u8], at_ms: u64) -> bool {
        let Ok((header, msg)) = parse_any(frame) else {
            return false;
        };
        match msg {
            MavMessage::ATTITUDE(a) if header.component_id == AUTOPILOT_COMPONENT => {
                let attitude = Attitude {
                    roll: a.roll,
                    pitch: a.pitch,
                    yaw: a.yaw,
                };
                if !(attitude.roll.is_finite()
                    && attitude.pitch.is_finite()
                    && attitude.yaw.is_finite())
                {
                    return false;
                }
                self.push_attitude(u64::from(a.time_boot_ms), attitude, at_ms);
                true
            }
            MavMessage::LOCAL_POSITION_NED(p) if header.component_id == AUTOPILOT_COMPONENT => {
                let ned = [p.x, p.y, p.z];
                if !ned.iter().all(|v| v.is_finite()) {
                    return false;
                }
                self.push_position(u64::from(p.time_boot_ms), ned, at_ms);
                true
            }
            MavMessage::HOME_POSITION(h) if header.component_id == AUTOPILOT_COMPONENT => {
                let home = Home {
                    lat_deg: f64::from(h.latitude) / 1e7,
                    lon_deg: f64::from(h.longitude) / 1e7,
                    alt_m: f64::from(h.altitude) / 1000.0,
                    local_ned: [h.x, h.y, h.z],
                };
                // 0, 0 is the "no home yet" a flight controller may send.
                if !(home.local_ned.iter().all(|v| v.is_finite())
                    && (h.latitude != 0 || h.longitude != 0)
                    && home.lat_deg.abs() <= 90.0
                    && home.lon_deg.abs() <= 180.0)
                {
                    return false;
                }
                self.set_home(home);
                true
            }
            // A reading at the sensor's maximum is its "no return" (the
            // autopilot reports an out-of-range sensor there), not a range.
            MavMessage::DISTANCE_SENSOR(d)
                if d.orientation == MavSensorOrientation::MAV_SENSOR_ROTATION_PITCH_270
                    && d.current_distance >= d.min_distance
                    && d.current_distance < d.max_distance
                    && d.current_distance > 0 =>
            {
                self.set_down(f32::from(d.current_distance) / 100.0, at_ms);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests;
