//! Where the camera looked from when it took a detection batch's frame.

use crate::core::Pilot;
use crate::fc::trail::TRAIL_MS;
use crate::obstacles::{BoxPlace, CameraFrom};

impl Pilot {
    /// Where the camera looked from when a detection batch's frame was
    /// taken, for the tracks it places on no world position: the vehicle's
    /// pose then and its height over the ground. A simulated camera stamps
    /// the frame in simulation time (`ts_sensor_ms`), the pilot's clock when
    /// it flies on the simulator's; a real one only on the host's
    /// CLOCK_MONOTONIC (`ts_ms`), aged against [`Pilot::mono_ns`]. A real
    /// frame older than the pose trail, or one the trail lacks, places
    /// nothing; one stamped on no clock the pilot shares (no host clock, or
    /// a simulation stamp off the pilot's clock) is placed from the pose now.
    pub(super) fn camera_from(
        &self,
        payload: &serde_json::Value,
        now_ms: u64,
    ) -> Result<CameraFrom, BoxPlace> {
        let stamp = |k: &str| payload.get(k).and_then(serde_json::Value::as_u64);
        let trail = TRAIL_MS;
        let mono_ms = (self.mono_ns)() / 1_000_000;
        let (taken, real) = match (stamp("ts_sensor_ms"), stamp("ts_ms")) {
            (Some(t), _) => (
                Some(t).filter(|t| *t <= now_ms && now_ms - t <= trail),
                false,
            ),
            (None, Some(t)) if mono_ms > 0 => {
                let age = mono_ms.saturating_sub(t);
                if age > trail {
                    return Err(BoxPlace::NoPose);
                }
                (Some(now_ms.checked_sub(age).ok_or(BoxPlace::NoPose)?), true)
            }
            _ => (None, false),
        };
        let pose = taken.and_then(|t| {
            let p = self.fc.trail.local_at(t)?;
            Some(([p.n, p.e, p.d], self.fc.trail.attitude_at(t)?))
        });
        if real && pose.is_none() {
            return Err(BoxPlace::NoPose);
        }
        pose.or_else(|| self.pos(now_ms).zip(self.fc.fresh_attitude(now_ms)))
            .zip(self.fc.rangefinder_agl(now_ms).or_else(|| self.agl(now_ms)))
            .map(|((ned, a), agl)| CameraFrom {
                ned,
                att: [a.roll, a.pitch, a.yaw],
                agl,
            })
            .ok_or(BoxPlace::NoPose)
    }
}
