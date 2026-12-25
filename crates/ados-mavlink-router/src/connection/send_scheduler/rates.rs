//! The message rates the router asks the flight controller for.
//!
//! A table is requested a few entries a second in its own order
//! ([`super::streams`]), so each lists first what the vehicle's control loops
//! read.

/// Per-message stream rates requested from the FC: `(MAVLink message id, Hz)`.
pub(super) const BASE_RATES: &[(u32, f32)] = &[
    (30, 10.0), // ATTITUDE
    (33, 5.0),  // GLOBAL_POSITION_INT
    (1, 2.0),   // SYS_STATUS
    (24, 2.0),  // GPS_RAW_INT
    (74, 4.0),  // VFR_HUD
    (65, 4.0),  // RC_CHANNELS
    (147, 1.0), // BATTERY_STATUS
    (0, 1.0),   // HEARTBEAT
];

/// [`BASE_RATES`] plus what a drone's onboard autonomy steers from: the local
/// NED position and velocity the guided setpoints are expressed in, the
/// downward rangefinder that gives height above ground, the optical flow and
/// the EKF status the flow-and-range position hold is judged by, attitude at
/// the rate an external-navigation odometry stamps roll and pitch from, the
/// GNSS fix at the rate a GNSS-loss source switch watches, and the rate
/// loop and motor outputs the pilot's supervised lift-off and airframe
/// health read (PID_TUNING needs `GCS_PID_MASK`; at the lift-off's own
/// rate, so a refresh never lowers it). The router owns these rates so the
/// plugins that read them never send competing requests.
pub(super) const DRONE_RATES: &[(u32, f32)] = &[
    (32, 50.0),  // LOCAL_POSITION_NED (the pilot's 50 Hz control loop)
    (30, 50.0),  // ATTITUDE
    (33, 5.0),   // GLOBAL_POSITION_INT
    (132, 20.0), // DISTANCE_SENSOR
    (245, 2.0),  // EXTENDED_SYS_STATE (landed and VTOL state)
    (193, 5.0),  // EKF_STATUS_REPORT
    (24, 5.0),   // GPS_RAW_INT
    (1, 2.0),    // SYS_STATUS
    (242, 0.2),  // HOME_POSITION
    (36, 25.0),  // SERVO_OUTPUT_RAW (motor outputs)
    (194, 25.0), // PID_TUNING (roll and pitch rate loop)
    (100, 20.0), // OPTICAL_FLOW
    (65, 4.0),   // RC_CHANNELS
    (42, 2.0),   // MISSION_CURRENT (mission state)
    (147, 1.0),  // BATTERY_STATUS
    (74, 4.0),   // VFR_HUD
    (285, 10.0), // GIMBAL_DEVICE_ATTITUDE_STATUS (AR camera attitude)
    (0, 1.0),    // HEARTBEAT
];

/// [`DRONE_RATES`] plus the sensor streams a capture session records: the
/// inertial, attitude, local position, GNSS, clock and pressure streams at
/// rates a visual-inertial pipeline can use. A superset of the drone table,
/// so ending a capture never hands a drone stream back to the FC default.
/// HIGHRES_IMU comes first: the RAW_IMU fallback counts from the request of
/// the whole table.
const CAPTURE_RATES: &[(u32, f32)] = &[
    (105, 200.0), // HIGHRES_IMU
    (32, 50.0),   // LOCAL_POSITION_NED
    (30, 50.0),   // ATTITUDE
    (31, 100.0),  // ATTITUDE_QUATERNION
    (33, 5.0),    // GLOBAL_POSITION_INT
    (132, 20.0),  // DISTANCE_SENSOR
    (245, 2.0),   // EXTENDED_SYS_STATE
    (193, 5.0),   // EKF_STATUS_REPORT
    (24, 10.0),   // GPS_RAW_INT
    (1, 2.0),     // SYS_STATUS
    (242, 0.2),   // HOME_POSITION
    (36, 25.0),   // SERVO_OUTPUT_RAW
    (194, 25.0),  // PID_TUNING
    (100, 20.0),  // OPTICAL_FLOW
    (65, 4.0),    // RC_CHANNELS
    (42, 2.0),    // MISSION_CURRENT
    (147, 1.0),   // BATTERY_STATUS
    (74, 4.0),    // VFR_HUD
    (285, 10.0),  // GIMBAL_DEVICE_ATTITUDE_STATUS
    (2, 1.0),     // SYSTEM_TIME
    (29, 10.0),   // SCALED_PRESSURE
    (0, 1.0),     // HEARTBEAT
];

/// The stream table for a node of `profile`: a visor always records sensor
/// streams, a drone records them while a capture session is active
/// (`capture_active`) and otherwise streams its autonomy inputs, every other
/// profile the base set.
pub(super) fn stream_rates(profile: &str, capture_active: bool) -> &'static [(u32, f32)] {
    match (profile, capture_active) {
        ("visor", _) | ("drone", true) => CAPTURE_RATES,
        ("drone", false) => DRONE_RATES,
        _ => BASE_RATES,
    }
}

/// Legacy data-stream groups requested via `REQUEST_DATA_STREAM`: `(MAV_DATA_STREAM
/// id, Hz)`. Sent only when `mavlink.legacy_stream_request` is on; see
/// [`crate::connection::FcConnection::tick_streams`]. Some firmwares (older
/// ArduPilot) honor only this legacy mechanism and ignore
/// `SET_MESSAGE_INTERVAL`, which is what the flag is for.
/// `MAV_DATA_STREAM_ALL` (id 0) is deliberately omitted: it would overlap the
/// specific groups and double-rate on any firmware that honored both.
pub(super) const STREAM_GROUPS: &[(u8, u16)] = &[
    (2, 2),   // EXTENDED_STATUS — SYS_STATUS, GPS_RAW_INT
    (6, 5),   // POSITION — GLOBAL_POSITION_INT
    (10, 10), // EXTRA1 — ATTITUDE
    (11, 4),  // EXTRA2 — VFR_HUD
    (3, 4),   // RC_CHANNELS
    // EXTRA3: ArduPilot sends DISTANCE_SENSOR, OPTICAL_FLOW and
    // EKF_STATUS_REPORT in this group (the SRn_EXTRA3 parameter in
    // libraries/GCS_MAVLink/GCS_MAVLink_Parameters.cpp).
    (12, 5),
];
