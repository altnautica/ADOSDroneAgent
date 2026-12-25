use super::*;
use ados_protocol::mavlink::ardupilotmega::{
    MavDistanceSensor, ATTITUDE_DATA, DISTANCE_SENSOR_DATA, HOME_POSITION_DATA,
    LOCAL_POSITION_NED_DATA,
};
use ados_protocol::mavlink::{serialize_v2, MavHeader};

fn line(topic: &str, publisher: &str, frame: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "v": 1, "topic": topic, "publisher": publisher, "ts_ms": 5,
        "payload": {"t_ns": 1, "frame": frame, "angle_start_rad": 0.0,
                    "angle_increment_rad": 0.0174533, "ranges_m": [3.0, 0.0, 4.5]},
    }))
    .unwrap()
}

#[test]
fn only_the_navigation_body_frame_scan_is_taken() {
    let feed = RangeFeed::default();
    assert!(!feed.apply_event_line(&line(SCAN_TOPIC, "com.example.spoof", "body_frd"), 0));
    assert!(!feed.apply_event_line(&line(SCAN_TOPIC, SCAN_PUBLISHER, "map_ned"), 0));
    assert!(!feed.apply_event_line(&line("follow.state", SCAN_PUBLISHER, "body_frd"), 0));
    assert!(!feed.apply_event_line(b"{not json", 0));
    assert!(feed.apply_event_line(&line(SCAN_TOPIC, SCAN_PUBLISHER, "body_frd"), 1_000));
    let snap = feed.snapshot(1_400);
    assert_eq!(snap.scan.unwrap().ranges_m, vec![3.0, 0.0, 4.5]);
    // Stale after half a second.
    assert!(feed.snapshot(1_600).scan.is_none());
}

fn frame(msg: &MavMessage) -> Vec<u8> {
    serialize_v2(
        MavHeader {
            system_id: 1,
            component_id: 1,
            sequence: 0,
        },
        msg,
    )
    .unwrap()
}

#[test]
fn the_downward_rangefinder_and_the_attitude_are_taken() {
    let feed = RangeFeed::default();
    let down = |orientation, cm| {
        MavMessage::DISTANCE_SENSOR(DISTANCE_SENSOR_DATA {
            min_distance: 20,
            max_distance: 1_200,
            current_distance: cm,
            mavtype: MavDistanceSensor::MAV_DISTANCE_SENSOR_LASER,
            orientation,
            ..DISTANCE_SENSOR_DATA::default()
        })
    };
    // A forward sensor, and a reading outside the sensor's span, are not.
    assert!(!feed.apply_mavlink(
        &frame(&down(MavSensorOrientation::MAV_SENSOR_ROTATION_NONE, 400)),
        0
    ));
    assert!(!feed.apply_mavlink(
        &frame(&down(
            MavSensorOrientation::MAV_SENSOR_ROTATION_PITCH_270,
            5_000
        )),
        0
    ));
    // The flight's rangefinder 12.4 m up reported 1200 cm of 1200: no return.
    assert!(!feed.apply_mavlink(
        &frame(&down(
            MavSensorOrientation::MAV_SENSOR_ROTATION_PITCH_270,
            1_200
        )),
        0
    ));
    assert!(feed.apply_mavlink(
        &frame(&down(
            MavSensorOrientation::MAV_SENSOR_ROTATION_PITCH_270,
            412
        )),
        10
    ));
    assert!(feed.apply_mavlink(
        &frame(&MavMessage::ATTITUDE(ATTITUDE_DATA {
            roll: 0.1,
            pitch: -0.2,
            ..ATTITUDE_DATA::default()
        })),
        10
    ));
    let s = feed.snapshot(100);
    assert_eq!(s.down_m, Some(4.12));
    assert_eq!(s.attitude, Some((0.1, -0.2)));
    assert!(!feed.apply_mavlink(b"garbage", 0));
}

fn att(roll: f32, pitch: f32, yaw: f32) -> Attitude {
    Attitude { roll, pitch, yaw }
}

fn close(a: Option<Attitude>, b: Attitude) -> bool {
    a.is_some_and(|a| {
        (a.roll - b.roll).abs() < 1e-5
            && (a.pitch - b.pitch).abs() < 1e-5
            && (a.yaw - b.yaw).abs() < 1e-5
    })
}

#[test]
fn the_attitude_history_interpolates_on_the_flight_controller_clock() {
    let feed = RangeFeed::default();
    assert_eq!(feed.attitude_at(FrameTime::FlightController(0.0)), None);
    // 20 Hz, arriving 30 ms after the stamp, one sample queued 40 ms more.
    feed.push_attitude(1_000, att(0.0, -0.1, 3.10), 5_030);
    feed.push_attitude(1_050, att(0.1, -0.2, -3.12), 5_120);
    feed.push_attitude(1_050, att(9.0, 9.0, 9.0), 5_121);
    feed.push_attitude(1_100, att(0.2, -0.2, -3.08), 5_130);
    // Between samples, yaw across the ±π seam the short way.
    let mid = feed
        .attitude_at(FrameTime::FlightController(1_025.0))
        .unwrap();
    assert!((mid.roll - 0.05).abs() < 1e-5 && (mid.pitch + 0.15).abs() < 1e-5);
    let seam = 3.10 + 0.5 * (std::f32::consts::TAU - 6.22);
    assert!((mid.yaw - seam).abs() < 1e-4, "{}", mid.yaw);
    // The engine's clock maps through the quickest arrival (30 ms).
    assert!(close(
        feed.attitude_at(FrameTime::Host(5_105.0)),
        att(0.15, -0.2, -3.10)
    ));
    // Held a little past the newest sample, never before the oldest.
    assert!(close(
        feed.attitude_at(FrameTime::FlightController(1_180.0)),
        att(0.2, -0.2, -3.08)
    ));
    assert_eq!(feed.attitude_at(FrameTime::FlightController(1_250.0)), None);
    assert_eq!(feed.attitude_at(FrameTime::FlightController(990.0)), None);
}

#[test]
fn a_simulated_instant_is_matched_to_when_this_host_heard_it() {
    let feed = RangeFeed::default();
    let sim = FrameTime::FlightController;
    assert_eq!(feed.received_at(sim(1_000.0)), None);
    assert_eq!(feed.received_at(FrameTime::Host(7.0)), Some(7.0));
    // A simulator at a quarter of real time: 100 ms of it take 400 ms.
    for i in 0..3 {
        feed.push_attitude(1_000 + 100 * i, att(0.0, 0.0, 0.0), 50_000 + 400 * i);
    }
    assert_eq!(feed.received_at(sim(1_150.0)), Some(50_600.0));
    assert_eq!(feed.received_at(sim(1_250.0)), Some(50_850.0));
    assert_eq!(feed.received_at(sim(1_400.0)), None);
    assert_eq!(feed.received_at(sim(900.0)), None);
}

#[test]
fn the_attitude_history_forgets_gaps_old_samples_and_a_restart() {
    let feed = RangeFeed::default();
    feed.push_attitude(1_000, att(0.0, 0.0, 0.0), 1_000);
    feed.push_attitude(1_400, att(0.4, 0.0, 0.0), 1_400);
    assert_eq!(feed.attitude_at(FrameTime::FlightController(1_200.0)), None);
    feed.push_attitude(1_000 + ATTITUDE_HISTORY_MS + 100, att(0.5, 0.0, 0.0), 6_000);
    assert_eq!(feed.attitude_at(FrameTime::FlightController(1_000.0)), None);
    assert!(feed
        .attitude_at(FrameTime::FlightController(5_100.0))
        .is_some());
    // The flight controller restarted: its clock went back.
    feed.push_attitude(20, att(0.7, 0.0, 0.0), 7_000);
    assert_eq!(feed.attitude_at(FrameTime::FlightController(1_400.0)), None);
    assert!(close(
        feed.attitude_at(FrameTime::FlightController(20.0)),
        att(0.7, 0.0, 0.0)
    ));
}

#[test]
fn only_the_autopilot_attitude_is_taken() {
    let feed = RangeFeed::default();
    let gimbal = serialize_v2(
        MavHeader {
            system_id: 1,
            component_id: 154,
            sequence: 0,
        },
        &MavMessage::ATTITUDE(ATTITUDE_DATA {
            time_boot_ms: 10,
            pitch: -1.0,
            ..ATTITUDE_DATA::default()
        }),
    )
    .unwrap();
    assert!(!feed.apply_mavlink(&gimbal, 10));
    assert_eq!(feed.attitude_at(FrameTime::FlightController(10.0)), None);
    assert!(feed.apply_mavlink(
        &frame(&MavMessage::ATTITUDE(ATTITUDE_DATA {
            time_boot_ms: 10,
            yaw: 1.5,
            ..ATTITUDE_DATA::default()
        })),
        12
    ));
    assert!(close(
        feed.attitude_at(FrameTime::FlightController(10.0)),
        att(0.0, 0.0, 1.5)
    ));
}

#[test]
fn the_autopilot_local_position_is_interpolated_at_a_frame() {
    let feed = RangeFeed::default();
    assert_eq!(feed.position_at(FrameTime::FlightController(0.0)), None);
    let pos = |ms, x: f32, y: f32| {
        MavMessage::LOCAL_POSITION_NED(LOCAL_POSITION_NED_DATA {
            time_boot_ms: ms,
            x,
            y,
            z: -5.0,
            ..LOCAL_POSITION_NED_DATA::default()
        })
    };
    assert!(feed.apply_mavlink(&frame(&pos(1_000, 2.0, 0.0)), 3_020));
    assert!(feed.apply_mavlink(&frame(&pos(1_100, 3.0, 1.0)), 3_120));
    assert!(!feed.apply_mavlink(&frame(&pos(1_200, f32::NAN, 1.0)), 3_220));
    let mid = feed
        .position_at(FrameTime::FlightController(1_050.0))
        .unwrap();
    assert!((mid[0] - 2.5).abs() < 1e-5 && (mid[1] - 0.5).abs() < 1e-5 && mid[2] == -5.0);
    // On the engine's clock, through the 20 ms arrival delay.
    let host = feed.position_at(FrameTime::Host(3_095.0)).unwrap();
    assert!((host[0] - 2.75).abs() < 1e-5, "{host:?}");
    assert_eq!(feed.position_at(FrameTime::FlightController(1_300.0)), None);
}

#[test]
fn the_autopilot_home_ties_the_globe_to_the_local_frame() {
    let feed = RangeFeed::default();
    let home = |lat, lon| {
        MavMessage::HOME_POSITION(HOME_POSITION_DATA {
            latitude: lat,
            longitude: lon,
            altitude: 12_500,
            x: 1.0,
            y: -2.0,
            z: 0.5,
            ..HOME_POSITION_DATA::default()
        })
    };
    // No home yet reads as 0, 0.
    assert!(!feed.apply_mavlink(&frame(&home(0, 0)), 0));
    assert_eq!(feed.home(), None);
    assert!(feed.apply_mavlink(&frame(&home(520_000_000, 45_000_000)), 0));
    assert_eq!(
        feed.home(),
        Some(Home {
            lat_deg: 52.0,
            lon_deg: 4.5,
            alt_m: 12.5,
            local_ned: [1.0, -2.0, 0.5],
        })
    );
}
