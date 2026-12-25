//! The camera gimbal attitude reading.

/// How long GIMBAL_DEVICE_ATTITUDE_STATUS stays preferred over
/// MOUNT_ORIENTATION after its last frame.
pub const GIMBAL_DEVICE_PREFERRED: std::time::Duration = std::time::Duration::from_secs(2);

/// A gimbal attitude reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gimbal {
    /// Degrees, negative looks down.
    pub pitch_deg: f64,
    /// Degrees; relative to the vehicle nose unless `earth_frame`.
    pub yaw_deg: f64,
    pub earth_frame: bool,
    pub at: std::time::Instant,
}

/// Whether `GIMBAL_DEVICE_ATTITUDE_STATUS.flags` put the yaw in the earth
/// frame: `YAW_IN_EARTH_FRAME` (64), or `YAW_LOCK` (16) without
/// `YAW_IN_VEHICLE_FRAME` (32).
pub fn yaw_in_earth_frame(flags: u32) -> bool {
    flags & 64 != 0 || (flags & 16 != 0 && flags & 32 == 0)
}

/// Pitch and yaw in degrees from a `[w, x, y, z]` quaternion (aerospace
/// ZYX order), as GIMBAL_DEVICE_ATTITUDE_STATUS carries it.
pub fn quat_pitch_yaw_deg(q: [f32; 4]) -> (f64, f64) {
    let [w, x, y, z] = q.map(f64::from);
    let pitch = (2.0 * (w * y - z * x)).clamp(-1.0, 1.0).asin();
    let yaw = (2.0 * (w * z + x * y)).atan2(1.0 - 2.0 * (y * y + z * z));
    (pitch.to_degrees(), yaw.to_degrees())
}
