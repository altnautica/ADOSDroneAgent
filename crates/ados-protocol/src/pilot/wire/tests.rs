use super::*;
use crate::pilot::{decode_distance, encode_distance, GoalKind};

#[test]
fn input_round_trips_through_encode_op() {
    let input = Input {
        src: "mc".into(),
        session: 7,
        seq: 42,
        t_ms: 1000,
        axes: [0.1, -0.5, 1.0, 0.0],
        buttons: 0b101,
    };
    let body = encode_op("input", &input).unwrap();
    assert_eq!(decode_request(&body).unwrap(), Request::Input(input));
}

#[test]
fn json_goal_frame_decodes_with_defaults() {
    let frame = serde_json::json!({
        "op": "goal", "lease_id": 3,
        "goal": {"kind": "orbit", "n": 1.0, "e": 2.0, "d": -4.0, "max_speed_mps": 5.0,
                 "subject_ne": [3.0, 4.0], "margin_m": 2.0}
    });
    let (req, _) = json_to_request_body(&frame).unwrap();
    let Request::Goal { lease_id, goal } = req else {
        panic!("not a goal")
    };
    assert_eq!(lease_id, 3);
    assert_eq!(goal.kind, GoalKind::Orbit);
    assert_eq!(goal.vn, 0.0);
    assert_eq!(goal.yaw, None);
    assert_eq!(goal.margin_m, Some(2.0));
    assert_eq!(goal.vel_mode, crate::pilot::VelMode::FeedForward);
    assert_eq!(goal.subject_sigma_m, None);
}

#[test]
fn a_goal_decodes_its_subject_sigma() {
    let frame = serde_json::json!({
        "op": "goal", "lease_id": 6,
        "goal": {"kind": "follow", "n": 1.0, "e": 2.0, "d": -4.0, "max_speed_mps": 6.0,
                 "subject_ne": [5.0, 2.0], "subject_sigma_m": 0.75}
    });
    let (req, _) = json_to_request_body(&frame).unwrap();
    let Request::Goal { goal, .. } = req else {
        panic!("not a goal")
    };
    assert_eq!(goal.subject_ne, Some([5.0, 2.0]));
    assert_eq!(goal.subject_sigma_m, Some(0.75));
    let body = encode_op("goal", &serde_json::json!({"lease_id": 6, "goal": goal})).unwrap();
    let Request::Goal { goal: back, .. } = decode_request(&body).unwrap() else {
        panic!("not a goal")
    };
    assert_eq!(back, goal);
}

#[test]
fn a_commanded_velocity_goal_decodes_its_vel_mode() {
    let frame = serde_json::json!({
        "op": "goal", "lease_id": 5,
        "goal": {"kind": "follow", "n": 1.0, "e": 2.0, "d": -4.0, "max_speed_mps": 6.0,
                 "vn": 1.5, "ve": 0.0, "vel_mode": "command"}
    });
    let (req, _) = json_to_request_body(&frame).unwrap();
    let Request::Goal { goal, .. } = req else {
        panic!("not a goal")
    };
    assert_eq!(goal.vel_mode, crate::pilot::VelMode::Command);
    let body = encode_op("goal", &serde_json::json!({"lease_id": 5, "goal": goal})).unwrap();
    let Request::Goal { goal: back, .. } = decode_request(&body).unwrap() else {
        panic!("not a goal")
    };
    assert_eq!(back, goal);
}

#[test]
fn a_follow_intent_goal_decodes_its_bands_and_round_trips() {
    let frame = serde_json::json!({
        "op": "goal", "lease_id": 9,
        "goal": {"kind": "follow_intent", "n": 1.0, "e": 2.0, "d": -5.0, "max_speed_mps": 6.0,
                 "vn": 1.4, "ve": 0.0, "subject_ne": [7.0, 2.0],
                 "standoff_band_m": [5.0, 8.0], "bearing_pref_deg": 180.0,
                 "height_band_m": [4.0, 6.0], "subject_ref": 12, "require_los": true}
    });
    let (req, _) = json_to_request_body(&frame).unwrap();
    let Request::Goal { goal, .. } = req else {
        panic!("not a goal")
    };
    assert_eq!(goal.kind, GoalKind::FollowIntent);
    assert_eq!(goal.standoff_band_m, Some([5.0, 8.0]));
    assert_eq!(goal.bearing_pref_deg, Some(180.0));
    assert_eq!(goal.bearing_frame, crate::pilot::BearingFrame::Subject);
    assert_eq!(goal.height_band_m, Some([4.0, 6.0]));
    assert_eq!(goal.subject_ref, Some(12));
    assert!(goal.require_los);
    let body = encode_op("goal", &serde_json::json!({"lease_id": 9, "goal": goal})).unwrap();
    let Request::Goal { goal: back, .. } = decode_request(&body).unwrap() else {
        panic!("not a goal")
    };
    assert_eq!(back, goal);
    // An intent without its preferences reads them unset (auto bearing).
    let frame = serde_json::json!({
        "op": "goal", "lease_id": 9,
        "goal": {"kind": "follow_intent", "n": 1.0, "e": 2.0, "d": -5.0, "max_speed_mps": 6.0}
    });
    let (req, _) = json_to_request_body(&frame).unwrap();
    let Request::Goal { goal, .. } = req else {
        panic!("not a goal")
    };
    assert_eq!(goal.bearing_pref_deg, None);
    assert_eq!(goal.standoff_band_m, None);
    assert!(!goal.require_los);
    // An orbit's bearing is over the ground.
    let frame = serde_json::json!({
        "op": "goal", "lease_id": 9,
        "goal": {"kind": "follow_intent", "n": 1.0, "e": 2.0, "d": -5.0, "max_speed_mps": 6.0,
                 "bearing_pref_deg": 45.0, "bearing_frame": "world"}
    });
    let (req, _) = json_to_request_body(&frame).unwrap();
    let Request::Goal { goal, .. } = req else {
        panic!("not a goal")
    };
    assert_eq!(goal.bearing_frame, crate::pilot::BearingFrame::World);
}

#[test]
fn unknown_and_setup_ops_pass_through() {
    let body = encode_op("setup.start", &serde_json::json!({"wizard": "ground"})).unwrap();
    match decode_request(&body).unwrap() {
        Request::Other { op, .. } => assert_eq!(op, "setup.start"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn missing_op_is_rejected() {
    let body = rmp_serde::to_vec_named(&serde_json::json!({"x": 1})).unwrap();
    assert!(matches!(decode_request(&body), Err(PilotWireError::NoOp)));
}

#[test]
fn malformed_input_names_the_op() {
    let body = encode_op("input", &serde_json::json!({"src": "mc"})).unwrap();
    match decode_request(&body) {
        Err(PilotWireError::Malformed { op, .. }) => assert_eq!(op, "input"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn avoid_state_wire_strings() {
    use crate::pilot::AvoidState;
    for (s, wire) in [
        (AvoidState::Clear, "clear"),
        (AvoidState::Detour, "detour"),
        (AvoidState::Blocked, "blocked"),
        (AvoidState::Off, "off"),
        (AvoidState::Stale, "stale"),
        (AvoidState::Unavailable, "unavailable"),
    ] {
        assert_eq!(serde_json::to_value(s).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<AvoidState>(serde_json::json!(wire)).unwrap(),
            s
        );
    }
}

#[test]
fn distance_code_covers_the_range() {
    assert_eq!(decode_distance(0), None);
    assert!((decode_distance(1).unwrap() - 0.2).abs() < 1e-4);
    assert!((decode_distance(255).unwrap() - 60.0).abs() < 0.05);
    for d in [0.3f32, 1.0, 2.0, 5.0, 12.0, 40.0] {
        let back = decode_distance(encode_distance(d)).unwrap();
        assert!((back - d).abs() / d < 0.02, "{d} -> {back}");
    }
}

#[tokio::test]
async fn framing_round_trips() {
    let (mut a, mut b) = tokio::io::duplex(1024);
    let body = encode_op("subscribe", &()).unwrap();
    write_msg(&mut a, &body).await.unwrap();
    drop(a);
    let got = read_msg(&mut b).await.unwrap().unwrap();
    assert_eq!(decode_request(&got).unwrap(), Request::Subscribe);
    assert!(read_msg(&mut b).await.unwrap().is_none());
}

fn decode_json(v: serde_json::Value) -> Request {
    json_to_request_body(&v).unwrap().0
}

#[test]
fn every_client_op_decodes() {
    use serde_json::json;
    assert_eq!(
        decode_json(json!({"op": "release", "src": "mc", "session": 4})),
        Request::Release {
            src: "mc".into(),
            session: 4
        }
    );
    assert_eq!(
        decode_json(json!({"op": "session.take", "src": "android", "session": 9})),
        Request::SessionTake {
            src: "android".into(),
            session: 9
        }
    );
    assert_eq!(
        decode_json(json!({"op": "hb", "src": "kiosk"})),
        Request::Hb {
            src: "kiosk".into()
        }
    );
    match decode_json(json!({"op": "lease.acquire", "holder": {"plugin_id": "p", "skill_id": "s"}}))
    {
        Request::LeaseAcquire {
            kind, activated_ms, ..
        } => assert_eq!((kind.as_str(), activated_ms), ("motion", None)),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        decode_json(json!({"op": "lease.release", "lease_id": 3})),
        Request::LeaseRelease { lease_id: 3 }
    );
    assert_eq!(
        decode_json(json!({"op": "goto", "n": 1.0, "e": 2.0, "d": -3.0})),
        Request::Goto {
            n: 1.0,
            e: 2.0,
            d: -3.0,
            yaw: None
        }
    );
    assert_eq!(
        decode_json(json!({"op": "swarm.goal", "vn": 1.0, "ve": 0.5, "vd": 0.0, "yaw": 1.5})),
        Request::SwarmGoal {
            vn: 1.0,
            ve: 0.5,
            vd: 0.0,
            yaw: Some(1.5)
        }
    );
    match decode_json(
        json!({"op": "view_demand", "cameras": {"main": ["obstacles"]},
        "models": {"main": {"frame_w": 1280, "frame_h": 720, "hfov_deg": 80.0, "vfov_deg": 50.0,
                            "tilt_down_deg": 10.0, "yaw_deg": 0.0}}}),
    ) {
        Request::ViewDemand(v) => {
            assert_eq!(v.cameras["main"], vec!["obstacles".to_owned()]);
            assert_eq!(v.models["main"].hfov_deg, 80.0);
        }
        other => panic!("{other:?}"),
    }
    match decode_json(json!({"op": "feed", "topic": "t", "payload": {"a": 1}})) {
        Request::Feed { topic, .. } => assert_eq!(topic, "t"),
        other => panic!("{other:?}"),
    }
    match decode_json(
        json!({"op": "action", "name": "launch", "src": "mc", "id": "x1",
        "args": {"after": "hold", "alt_m": 3}}),
    ) {
        Request::Action(a) => {
            assert_eq!(a.id.as_deref(), Some("x1"));
            assert_eq!(a.args.unwrap()["after"], "hold");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_client_op_round_trips_through_encode_request() {
    use serde_json::json;
    for frame in [
        json!({"op": "input", "src": "mc", "session": 2, "seq": 7, "t_ms": 9,
            "axes": [0.1, -0.2, 0.5, 0.0], "buttons": 3}),
        json!({"op": "release", "src": "mc", "session": 4}),
        json!({"op": "session.take", "src": "android", "session": 9}),
        json!({"op": "hb", "src": "kiosk"}),
        json!({"op": "bye", "src": "kiosk"}),
        json!({"op": "action", "name": "launch", "src": "mc", "id": "x1", "args": {"alt_m": 3}}),
        json!({"op": "lease.acquire", "holder": {"plugin_id": "p", "skill_id": "s"}, "kind": "motion"}),
        json!({"op": "lease.release", "lease_id": 3}),
        json!({"op": "goal", "lease_id": 3, "goal": {"kind": "orbit", "n": 1.0, "e": 2.0,
            "d": -4.0, "max_speed_mps": 5.0, "subject_ne": [3.0, 4.0], "margin_m": 2.0}}),
        json!({"op": "goto", "n": 1.0, "e": 2.0, "d": -3.0, "yaw": 0.5}),
        json!({"op": "swarm.goal", "vn": 1.0, "ve": 0.5, "vd": 0.0}),
        json!({"op": "subscribe"}),
        json!({"op": "view_demand", "cameras": {"main": ["obstacles"]}}),
        json!({"op": "feed", "topic": "t", "payload": {"a": 1}}),
        json!({"op": "setup.start", "wizard": "air"}),
    ] {
        let req = decode_json(frame.clone());
        let body = encode_request(&req).unwrap();
        assert_eq!(decode_request(&body).unwrap(), req, "{frame}");
    }
}

#[test]
fn string_session_is_rejected() {
    let frame = serde_json::json!({"op": "input", "src": "mc", "session": "abc", "seq": 1, "t_ms": 1,
        "axes": [0.0, 0.0, 0.0, 0.0], "buttons": 0});
    assert!(matches!(
        json_to_request_body(&frame),
        Err(PilotWireError::Malformed { .. })
    ));
}

#[tokio::test]
async fn zero_length_and_oversized_frames_are_errors() {
    let zero = 0u32.to_be_bytes();
    assert!(read_msg(&mut &zero[..]).await.is_err());
    let big = (PILOT_MAX_FRAME as u32 + 1).to_be_bytes();
    assert!(read_msg(&mut &big[..]).await.is_err());
    let truncated = [0u8, 0, 0, 8, 1, 2];
    assert!(read_msg(&mut &truncated[..]).await.is_err());
}

#[test]
fn wire_floats_are_short_decimals() {
    let v = serde_json::to_value(crate::pilot::wire(2.4)).unwrap();
    assert_eq!(v.to_string(), "2.4");
}

#[test]
fn the_registry_version_records_every_change_of_the_messages() {
    // `state.armed`, `state.landed` (v2), `state.fc_mode` and
    // `state.fc_mode_name` (v3) are null while the FC link is down: changes
    // of the state message's shape, so the contract version moved with them
    // and the registry describes them. v4: a goal's velocity may be the
    // whole commanded velocity (`goal.vel_mode`). v5: a goal's subject
    // carries its error (`goal.subject_sigma_m`). v6: the `follow_intent`
    // goal kind. v7: a surface's frame names the drone it is for. v8: by device
    // id (`target_device`).
    assert_eq!(crate::pilot::PILOT_V1_VERSION, 8);
    let meta = crate::contracts::CONTRACTS
        .iter()
        .find(|c| c.id == "pilot.v1")
        .expect("pilot.v1 is registered");
    for text in [
        "armed and landed are null",
        "fc_mode and fc_mode_name are null",
        "goal.vel_mode",
        "goal.subject_sigma_m",
        "follow_intent",
        "standoff_band_m",
        "bearing_pref_deg",
        "height_band_m",
        "subject_ref",
        "require_los",
        "target_device",
        "target_required",
        "delivery_unknown",
    ] {
        assert!(meta.description.contains(text), "{}", meta.description);
    }
}

#[test]
fn speed_cap_is_omitted_until_set() {
    let mut s = crate::pilot::PilotState::default();
    let v = serde_json::to_value(&s).unwrap();
    assert!(v.get("speed_cap").is_none(), "{v}");
    s.speed_cap = Some(crate::pilot::SpeedCap::new("gnss-denied", 2.0));
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(
        v["speed_cap"],
        serde_json::json!({"reason": "gnss-denied", "v_h_mps": 2.0})
    );
    let back: crate::pilot::PilotState = serde_json::from_value(v).unwrap();
    assert_eq!(back, s);
}

#[test]
fn sensors_serialise_with_the_contract_shape() {
    use crate::pilot::{
        FlowState, LidarDriverHealth, LidarState, PilotState, RangeState, SensorHealth,
    };
    let s = PilotState::default();
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v.get("sensors"), Some(&serde_json::Value::Null));
    let mut h = SensorHealth::default();
    h.flow.state = FlowState::Low;
    h.flow.quality = Some(90);
    h.flow.rate_hz = Some(20.0);
    h.flow.age_ms = Some(40);
    h.range.state = RangeState::OutOfRange;
    h.range.age_ms = Some(30);
    h.lidar.state = LidarState::Degraded;
    h.lidar.rate_hz = Some(6.5);
    h.lidar.health = Some(LidarDriverHealth::Warning);
    h.lidar.age_ms = Some(100);
    let s = PilotState {
        sensors: Some(h),
        ..PilotState::default()
    };
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(
        v["sensors"],
        serde_json::json!({
            "flow": {"state": "low", "quality": 90, "rate_hz": 20.0, "age_ms": 40},
            "range": {"state": "out_of_range", "height_m": null, "age_ms": 30},
            "lidar": {"state": "degraded", "rate_hz": 6.5, "health": "warning", "age_ms": 100}
        })
    );
    let absent = serde_json::to_value(SensorHealth::default()).unwrap();
    assert_eq!(
        absent,
        serde_json::json!({
            "flow": {"state": "absent", "quality": null, "rate_hz": null, "age_ms": null},
            "range": {"state": "absent", "height_m": null, "age_ms": null},
            "lidar": {"state": "absent", "rate_hz": null, "health": null, "age_ms": null}
        })
    );
    let back: PilotState = serde_json::from_value(v).unwrap();
    assert_eq!(back, s);
    // A scanning lidar that sees nothing has its own word.
    assert_eq!(
        serde_json::to_value(LidarState::NoReturns).unwrap(),
        "no_returns"
    );
    let back: LidarState = serde_json::from_value(serde_json::json!("no_returns")).unwrap();
    assert_eq!(back, LidarState::NoReturns);
}

#[test]
fn command_and_shadow_are_omitted_until_set_and_round_trip() {
    use crate::pilot::{PilotCommand, ShadowCommand, FRAME_FC_LOCAL_NED};
    let mut s = crate::pilot::PilotState::default();
    let v = serde_json::to_value(&s).unwrap();
    assert!(
        v.get("command").is_none() && v.get("shadow").is_none(),
        "{v}"
    );
    let mut c = PilotCommand::new(1_700_000_000_123);
    c.goal_ned = Some([20.0, 0.0, -5.0]);
    c.target_ne = Some([4.0, 1.0]);
    c.ask_vel_ne = [6.0, 0.0];
    c.cmd_vel_ne = [1.2, 0.0];
    c.sp_vel_ned = [1.2, 0.0, 0.0];
    c.v_cap_mps = 6.0;
    c.limits = vec!["obstacle".into(), "obstacle_closing".into()];
    s.command = Some(c);
    let mut sh = ShadowCommand::new("trajectory", 1_700_000_000_100);
    sh.vel_ne = [3.0, 0.5];
    sh.path_ne = vec![[0.0, 0.0], [3.0, 0.5]];
    s.shadow = Some(sh);
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["command"]["frame"], FRAME_FC_LOCAL_NED);
    assert_eq!(v["command"]["cmd_vel_ne"], serde_json::json!([1.2, 0.0]));
    assert_eq!(
        v["command"]["limits"],
        serde_json::json!(["obstacle", "obstacle_closing"])
    );
    assert_eq!(v["shadow"]["source"], "trajectory");
    assert_eq!(v["shadow"]["live"], false);
    let back: crate::pilot::PilotState = serde_json::from_value(v).unwrap();
    assert_eq!(back, s);
}

#[test]
fn goal_kind_and_view_are_omitted_until_set_and_round_trip() {
    use crate::pilot::{FollowView, PilotState};
    let mut s = PilotState::default();
    let v = serde_json::to_value(&s).unwrap();
    assert!(
        v.get("goal_kind").is_none() && v.get("view").is_none(),
        "{v}"
    );
    // An older pilot's frame (no fields) reads as none.
    let back: PilotState = serde_json::from_value(v).unwrap();
    assert_eq!((back.goal_kind, back.view), (None, None));
    s.goal_kind = Some(GoalKind::FollowIntent);
    s.view = Some(FollowView::new(15.0, 8.0, 4.5, 0.75));
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["goal_kind"], "follow_intent");
    assert_eq!(
        v["view"],
        serde_json::json!({"bearing_deg": 15.0, "radius_m": 8.0, "height_m": 4.5, "visibility": 0.75})
    );
    let back: PilotState = serde_json::from_value(v).unwrap();
    assert_eq!(back, s);
    for (kind, wire) in [
        (GoalKind::Follow, "follow"),
        (GoalKind::Orbit, "orbit"),
        (GoalKind::Position, "position"),
        (GoalKind::Vantage, "vantage"),
        (GoalKind::FollowIntent, "follow_intent"),
    ] {
        s.goal_kind = Some(kind);
        assert_eq!(serde_json::to_value(&s).unwrap()["goal_kind"], wire);
        assert_eq!(kind.as_str(), wire);
    }
}

#[test]
fn profile_limits_and_stick_are_omitted_until_set_and_round_trip() {
    use crate::pilot::{PilotCommand, PilotState, Profile, ProfileLimits, StickCommand};
    let mut s = PilotState::default();
    let v = serde_json::to_value(&s).unwrap();
    assert!(
        v.get("profile_limits").is_none() && v.get("stick").is_none(),
        "{v}"
    );
    let lim = ProfileLimits {
        profile: Profile::Normal,
        v_h_mps: 7.0,
        v_up_mps: 2.5,
        v_down_mps: 1.5,
        yaw_dps: 90.0,
        a_acc_mps2: 2.0,
        a_brk_mps2: 2.5,
        jerk_mps3: 5.0,
        a_v_mps2: 1.0,
        yaw_dps2: 180.0,
        expo_h: 0.25,
        expo_v: 0.3,
        expo_yaw: 0.2,
        stop_m: ProfileLimits::stop_distance_m(7.0, 2.5, 5.0),
        margin_m: 2.0,
    };
    let stick = StickCommand {
        ask_ne_mps: [7.0, 0.0],
        ask_vz_mps: 0.5,
        ask_yaw_dps: -10.0,
        v_ne_mps: [3.0, 0.0],
        a_ne_mps2: [2.0, 0.0],
        vz_mps: 0.25,
        yaw_rate_dps: -5.0,
        braking: false,
        input_age_ms: 24,
        input_seq: 1234,
    };
    s.profile_limits = Some(lim);
    s.stick = Some(stick);
    let mut c = PilotCommand::new(1_700_000_000_123);
    c.stick = Some(stick);
    c.profile_limits = Some(lim);
    s.command = Some(c);
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["profile_limits"]["profile"], "normal");
    assert_eq!(v["profile_limits"]["a_brk_mps2"], 2.5);
    assert_eq!(v["stick"]["input_seq"], 1234);
    assert_eq!(v["stick"]["ask_ne_mps"], serde_json::json!([7.0, 0.0]));
    assert_eq!(v["command"]["stick"]["braking"], false);
    assert_eq!(v["command"]["profile_limits"]["yaw_dps2"], 180.0);
    let back: PilotState = serde_json::from_value(v).unwrap();
    assert_eq!(back, s);
    // A goal tick's command carries neither.
    let v = serde_json::to_value(PilotCommand::new(1)).unwrap();
    assert!(
        v.get("stick").is_none() && v.get("profile_limits").is_none(),
        "{v}"
    );
}

#[test]
fn the_stop_distance_is_the_kinematic_one() {
    use crate::pilot::ProfileLimits;
    // Release from full speed at each profile's brake and jerk.
    let cine = ProfileLimits::stop_distance_m(3.0, 2.0, 4.0);
    let normal = ProfileLimits::stop_distance_m(7.0, 2.5, 5.0);
    let sport = ProfileLimits::stop_distance_m(10.0, 2.5, 5.0);
    assert!((cine - 3.45).abs() < 1e-4, "{cine}");
    assert!((normal - 12.6).abs() < 1e-4, "{normal}");
    assert!((sport - 24.0).abs() < 1e-4, "{sport}");
    assert_eq!(ProfileLimits::stop_distance_m(0.0, 2.5, 5.0), 0.0);
}

#[test]
fn a_vantage_goal_decodes_with_its_spec_and_hypotheses() {
    let frame = serde_json::json!({
        "op": "goal", "lease_id": 4,
        "goal": {"kind": "vantage", "n": 0.0, "e": 0.0, "d": -5.0, "max_speed_mps": 2.0,
                 "vantage": {"predicted_ne": [7.0, 1.0], "cov_ne": [0.5, 0.0, 0.5],
                             "sigma_k": 1.0, "standoff_m": 5.0, "max_radius_m": 12.0,
                             "anchor_ne": [0.0, 0.0], "hypotheses_ne": [[3.0, 0.0]]}}
    });
    let (req, _) = json_to_request_body(&frame).unwrap();
    let Request::Goal { goal, .. } = req else {
        panic!("not a goal")
    };
    assert_eq!(goal.kind, GoalKind::Vantage);
    let v = goal.vantage.expect("vantage spec");
    assert_eq!(v.predicted_ne, [7.0, 1.0]);
    assert_eq!(v.hypotheses_ne, vec![[3.0, 0.0]]);
}

#[test]
fn a_vantage_spec_without_hypotheses_decodes_empty() {
    let v: crate::pilot::VantageSpec = serde_json::from_value(serde_json::json!({
        "predicted_ne": [1.0, 2.0], "cov_ne": [0.1, 0.0, 0.1], "sigma_k": 2.0,
        "standoff_m": 4.0, "max_radius_m": 10.0, "anchor_ne": [0.0, 0.0]
    }))
    .unwrap();
    assert!(v.hypotheses_ne.is_empty());
}

#[test]
fn goal_status_states_are_kebab_case_on_the_wire() {
    let mut s = GoalStatus::new(9, VantageState::NoVantage, 0.0);
    s.occluder_width_m = Some(2.5);
    let v = serde_json::to_value(&s).unwrap();
    assert_eq!(v["state"], "no-vantage");
    assert_eq!(v["lease_id"], 9);
    let body = encode_op("goal.status", &s).unwrap();
    let (op, _) = peek_op(&body).unwrap();
    assert_eq!(op, "goal.status");
    let back: GoalStatus = serde_json::from_value(v).unwrap();
    assert_eq!(back, s);
}

#[test]
fn a_lease_request_carries_when_its_skill_was_switched_on() {
    let request = |activated_ms| Request::LeaseAcquire {
        holder: Holder {
            plugin_id: "com.example.follow".into(),
            skill_id: "follow-me".into(),
        },
        kind: "motion".into(),
        activated_ms,
    };
    for at in [Some(1_234_567), None] {
        let body = encode_request(&request(at)).unwrap();
        assert_eq!(decode_request(&body).unwrap(), request(at));
        // An unknown time is left out, not sent as null.
        let (_, map) = peek_op(&body).unwrap();
        let sent = map
            .as_map()
            .unwrap()
            .iter()
            .any(|(k, _)| k.as_str() == Some("activated_ms"));
        assert_eq!(sent, at.is_some());
    }
}
