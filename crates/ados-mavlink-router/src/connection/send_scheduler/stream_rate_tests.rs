use std::time::{Duration, Instant};

use super::own_acks::ACK_TIMEOUT;
use super::rates::{BASE_RATES, DRONE_RATES, STREAM_GROUPS};
use super::streams::STREAM_ASKS_PER_TICK;
use super::tests::{tick_streams_out, CapturingWriter};
use super::*;
use crate::config::MavlinkConfig;
use crate::connection::imu_fallback::{ImuStream, HIGHRES_TIMEOUT};
use crate::param_cache::ParamCache;
use crate::state::VehicleState;

fn rate(table: &[(u32, f32)], id: u32) -> Option<f32> {
    let hits: Vec<f32> = table.iter().filter(|e| e.0 == id).map(|e| e.1).collect();
    assert!(hits.len() <= 1, "message {id} listed twice");
    hits.first().copied()
}

#[test]
fn base_table_outside_capture() {
    for (profile, capture) in [
        ("ground-station", false),
        ("ground-station", true),
        ("workstation", true),
    ] {
        let t = stream_rates(profile, capture);
        assert_eq!(t, BASE_RATES, "{profile} capture={capture}");
        assert_eq!(rate(t, 105), None);
        assert_eq!(rate(t, 24), Some(2.0));
        assert_eq!(rate(t, 32), None);
    }
}

#[test]
fn drone_table_streams_the_autonomy_inputs() {
    let t = stream_rates("drone", false);
    assert_eq!(t, DRONE_RATES);
    assert_eq!(rate(t, 32), Some(50.0), "LOCAL_POSITION_NED");
    assert_eq!(rate(t, 42), Some(2.0), "MISSION_CURRENT");
    assert_eq!(rate(t, 242), Some(0.2), "HOME_POSITION");
    assert_eq!(rate(t, 285), Some(10.0), "GIMBAL_DEVICE_ATTITUDE_STATUS");
    assert_eq!(rate(t, 245), Some(2.0), "EXTENDED_SYS_STATE");
    assert_eq!(rate(t, 132), Some(20.0), "DISTANCE_SENSOR");
    assert_eq!(rate(t, 30), Some(50.0), "ATTITUDE");
    assert_eq!(rate(t, 24), Some(5.0), "GPS_RAW_INT");
    assert_eq!(rate(t, 100), Some(20.0), "OPTICAL_FLOW");
    assert_eq!(rate(t, 193), Some(5.0), "EKF_STATUS_REPORT");
    // The supervised lift-off and airframe health read the rate loop and
    // the motor outputs, at the lift-off's own 25 Hz.
    assert_eq!(rate(t, 36), Some(25.0), "SERVO_OUTPUT_RAW");
    assert_eq!(rate(t, 194), Some(25.0), "PID_TUNING");
    assert_eq!(rate(t, 105), None, "no capture streams outside a capture");
    // Every base stream is requested, at its base rate unless raised.
    for &(id, hz) in BASE_RATES {
        let got = rate(t, id).expect("base stream kept");
        assert!(got >= hz, "base stream {id}");
    }
    // The capture table is a superset, so a capture never drops a drone stream
    // and ending one never hands it back to the FC default.
    let capture = stream_rates("drone", true);
    for &(id, hz) in DRONE_RATES {
        let got = rate(capture, id).expect("drone stream kept while capturing");
        assert!(got >= hz, "message {id}");
    }
}

#[test]
fn capture_table_for_visor_always_and_drone_while_capturing() {
    for (profile, capture) in [("visor", false), ("visor", true), ("drone", true)] {
        let t = stream_rates(profile, capture);
        assert_eq!(rate(t, 105), Some(200.0), "HIGHRES_IMU");
        assert_eq!(rate(t, 31), Some(100.0), "ATTITUDE_QUATERNION");
        assert_eq!(rate(t, 32), Some(50.0), "LOCAL_POSITION_NED");
        assert_eq!(
            rate(t, 24),
            Some(10.0),
            "GPS_RAW_INT raised, not duplicated"
        );
        assert_eq!(rate(t, 2), Some(1.0), "SYSTEM_TIME");
        assert_eq!(rate(t, 100), Some(20.0), "OPTICAL_FLOW");
        assert_eq!(rate(t, 193), Some(5.0), "EKF_STATUS_REPORT");
        assert_eq!(rate(t, 132), Some(20.0), "DISTANCE_SENSOR");
        assert_eq!(rate(t, 29), Some(10.0), "SCALED_PRESSURE");
        // Every base stream is still requested, at its base rate unless raised.
        for &(id, hz) in BASE_RATES {
            let got = rate(t, id).expect("base stream kept");
            assert!(got >= hz, "message {id}");
        }
    }
}

#[test]
fn legacy_groups_include_extra3_for_the_flow_and_ekf_streams() {
    // MAV_DATA_STREAM_EXTRA3 (12) carries OPTICAL_FLOW, DISTANCE_SENSOR and
    // EKF_STATUS_REPORT on ArduPilot.
    let extra3: Vec<u16> = STREAM_GROUPS
        .iter()
        .filter(|g| g.0 == 12)
        .map(|g| g.1)
        .collect();
    assert_eq!(extra3, vec![5]);
}

#[test]
fn highres_fallback_state_machine() {
    let t0 = Instant::now();
    let s = ImuStream::Idle;
    // Not requested: a stray HIGHRES_IMU and time change nothing.
    assert_eq!(s.highres_seen(), ImuStream::Idle);
    assert_eq!(s.poll(t0 + HIGHRES_TIMEOUT * 2), ImuStream::Idle);

    let waiting = s.requested(t0);
    assert_eq!(waiting, ImuStream::Waiting(t0));
    // A later request does not restart the clock.
    assert_eq!(waiting.requested(t0 + Duration::from_secs(3)), waiting);
    let just_before = t0 + HIGHRES_TIMEOUT - Duration::from_millis(1);
    assert_eq!(waiting.poll(just_before), waiting);
    assert!(!waiting.poll(just_before).substitutes_raw());

    let fallen = waiting.poll(t0 + HIGHRES_TIMEOUT);
    assert_eq!(fallen, ImuStream::RawFallback);
    assert!(fallen.substitutes_raw());
    // A late HIGHRES_IMU switches back for good.
    let highres = fallen.highres_seen();
    assert_eq!(highres, ImuStream::Highres);
    assert_eq!(highres.poll(t0 + HIGHRES_TIMEOUT * 10), ImuStream::Highres);
    // Answered inside the window: never falls back.
    let answered = waiting.highres_seen();
    assert_eq!(answered.poll(t0 + HIGHRES_TIMEOUT * 2), ImuStream::Highres);
}

/// A link of `profile` with an open transport and a capturing writer.
async fn link(
    profile: &str,
) -> (
    std::sync::Arc<FcConnection>,
    std::sync::mpsc::Receiver<Vec<u8>>,
) {
    let state = std::sync::Arc::new(tokio::sync::Mutex::new(VehicleState::default()));
    let params = std::sync::Arc::new(tokio::sync::Mutex::new(ParamCache::new(
        "/tmp/ados-test-params.json",
    )));
    let cfg = MavlinkConfig {
        profile: profile.into(),
        ..MavlinkConfig::default()
    };
    let conn = FcConnection::new(cfg, state, params);
    conn.latch_fc_identity(1, 1);
    let (tx, rx) = std::sync::mpsc::channel();
    conn.connected.store(true, Ordering::Relaxed);
    *conn.io.writer.lock().await = Some(Box::pin(CapturingWriter(tx)));
    (conn, rx)
}

/// `(message id, interval µs)` of every SET_MESSAGE_INTERVAL written.
fn intervals(rx: &std::sync::mpsc::Receiver<Vec<u8>>) -> Vec<(u32, f32)> {
    let mut buf: Vec<u8> = rx.try_iter().flatten().collect();
    crate::connection::framing::extract_frames(&mut buf)
        .iter()
        .filter_map(|f| match mavlink::parse_v2(f) {
            Ok((_, MavMessage::COMMAND_LONG(c))) => Some((c.param1 as u32, c.param2)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn unanswered_highres_request_switches_to_raw_imu_at_once() {
    let (conn, wrx) = link("visor").await;

    tick_streams_out(&conn).await;
    let first = intervals(&wrx);
    assert!(
        first.contains(&(105, 5_000.0)),
        "HIGHRES_IMU at 200 Hz: {first:?}"
    );
    assert!(!first.iter().any(|e| e.0 == 27));
    assert!(matches!(
        conn.sensor_streams().imu_state(),
        ImuStream::Waiting(_)
    ));

    // Inside the window nothing is re-sent (the cadence is not due).
    conn.tick_streams().await;
    assert!(intervals(&wrx).is_empty());

    // Age the request past the timeout: the next tick re-requests at once
    // with RAW_IMU at 50 Hz in place of HIGHRES_IMU, and hands HIGHRES_IMU
    // back to the FC's default rate.
    let aged = Instant::now() - HIGHRES_TIMEOUT - Duration::from_millis(1);
    conn.sensor_streams().reset_link();
    conn.sensor_streams()
        .requested(true, stream_rates("visor", false), aged);
    tick_streams_out(&conn).await;
    let second = intervals(&wrx);
    assert!(
        second.contains(&(27, 20_000.0)),
        "RAW_IMU at 50 Hz: {second:?}"
    );
    assert!(
        second.contains(&(105, 0.0)),
        "HIGHRES_IMU back at its default rate: {second:?}"
    );
    assert!(
        !second.iter().any(|e| e.1 < 0.0),
        "nothing stopped: {second:?}"
    );
    assert!(!second.contains(&(105, 5_000.0)));
    assert_eq!(conn.sensor_streams().imu_state(), ImuStream::RawFallback);
    assert_eq!(
        serde_json::Value::Object(conn.sensor_streams().sensor_rates_hz()),
        serde_json::json!({"fc_raw_imu": 50.0, "fc_baro": 10.0})
    );

    // The FC starts answering HIGHRES_IMU: back to the HIGHRES request, and
    // RAW_IMU returns to its default rate.
    conn.sensor_streams().highres_seen();
    tick_streams_out(&conn).await;
    let third = intervals(&wrx);
    assert!(third.contains(&(105, 5_000.0)), "{third:?}");
    assert!(third.contains(&(27, 0.0)), "{third:?}");
}

#[tokio::test]
async fn capture_end_restores_the_default_rate_of_every_capture_only_stream() {
    let (conn, wrx) = link("drone").await;
    conn.sensor_streams().set_capture_active(true);
    tick_streams_out(&conn).await;
    assert!(intervals(&wrx).contains(&(105, 5_000.0)));
    assert_eq!(
        serde_json::Value::Object(conn.sensor_streams().sensor_rates_hz()),
        serde_json::json!({"fc_imu": 200.0, "fc_baro": 10.0})
    );

    conn.sensor_streams().set_capture_active(false);
    tick_streams_out(&conn).await;
    let after = intervals(&wrx);
    let restored: Vec<u32> = after.iter().filter(|e| e.1 == 0.0).map(|e| e.0).collect();
    assert_eq!(restored, vec![105, 31, 2, 29], "{after:?}");
    // The drone's own autonomy inputs stay requested at the drone rate.
    assert!(after.contains(&(32, 20_000.0)), "{after:?}");
    assert!(after.contains(&(132, 50_000.0)), "{after:?}");
    // Never a stop: -1 would kill ArduPilot's own SRx default streams.
    assert!(!after.iter().any(|e| e.1 < 0.0), "{after:?}");
    // GPS_RAW_INT stays, back at the drone rate (5 Hz).
    assert!(after.contains(&(24, 200_000.0)), "{after:?}");
    assert!(conn.sensor_streams().sensor_rates_hz().is_empty());
    // Nothing more to hand back on the next refresh.
    *conn.sched.last_stream_req.lock().unwrap() = None;
    tick_streams_out(&conn).await;
    let next = intervals(&wrx);
    assert!(!next.is_empty() && !next.iter().any(|e| e.1 <= 0.0));
}

#[tokio::test]
async fn the_table_goes_out_three_requests_per_tick() {
    let (conn, wrx) = link("drone").await;
    assert_eq!(STREAM_ASKS_PER_TICK, 3);
    let mut asked = Vec::new();
    while asked.len() < DRONE_RATES.len() {
        conn.tick_streams().await;
        let sent = intervals(&wrx);
        let left = DRONE_RATES.len() - asked.len();
        assert_eq!(sent.len(), left.min(3), "after {asked:?}");
        asked.extend(sent.iter().map(|e| e.0));
    }
    let table: Vec<u32> = DRONE_RATES.iter().map(|e| e.0).collect();
    assert_eq!(asked, table, "every stream once, in the table's order");
    conn.tick_streams().await;
    assert!(intervals(&wrx).is_empty(), "nothing before the refresh");
}

#[tokio::test]
async fn a_link_lost_halfway_through_the_table_gets_the_whole_table_again() {
    let (conn, wrx) = link("drone").await;
    conn.tick_streams().await;
    assert_eq!(intervals(&wrx).len(), 3);
    conn.end_session().await;
    let (tx, wrx) = std::sync::mpsc::channel();
    conn.connected.store(true, Ordering::Relaxed);
    *conn.io.writer.lock().await = Some(Box::pin(CapturingWriter(tx)));
    tick_streams_out(&conn).await;
    assert_eq!(intervals(&wrx).len(), DRONE_RATES.len());
}

/// The router's own command counts as unanswered unless its ACK comes back
/// off the link.
#[tokio::test]
async fn an_own_command_without_an_ack_is_counted() {
    use ados_protocol::mavlink::ardupilotmega::{MavResult, COMMAND_ACK_DATA};
    let (conn, _wrx) = link("drone").await;
    let from_fc = |msg: MavMessage| {
        let header = MavHeader {
            system_id: 1,
            component_id: 1,
            sequence: 0,
        };
        mavlink::serialize_v2(header, &msg).unwrap()
    };
    let mut session = conn.link_session();
    let heartbeat = from_fc(MavMessage::HEARTBEAT(HEARTBEAT_DATA {
        custom_mode: 0,
        mavtype: MavType::MAV_TYPE_QUADROTOR,
        autopilot: MavAutopilot::MAV_AUTOPILOT_ARDUPILOTMEGA,
        base_mode: MavModeFlag::empty(),
        system_status: MavState::MAV_STATE_STANDBY,
        mavlink_version: 3,
    }));
    conn.ingest(&mut session, &heartbeat).await;

    assert!(conn.send_set_mode(6).await);
    let ack = from_fc(MavMessage::COMMAND_ACK(COMMAND_ACK_DATA {
        command: MavCmd::MAV_CMD_DO_SET_MODE,
        result: MavResult::MAV_RESULT_ACCEPTED,
    }));
    conn.ingest(&mut session, &ack).await;
    let late = |conn: &FcConnection| conn.clock.now() + ACK_TIMEOUT;
    conn.sched.own_acks.expire(late(&conn));
    assert_eq!(conn.command_acks_missing(), 0);

    assert!(conn.send_set_mode(6).await);
    conn.sched.own_acks.expire(late(&conn));
    assert_eq!(conn.command_acks_missing(), 1);
}
