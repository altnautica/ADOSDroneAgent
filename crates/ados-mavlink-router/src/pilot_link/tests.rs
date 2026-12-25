use super::*;
use ados_protocol::mavlink::ardupilotmega::*;
use ados_protocol::mavlink::{serialize_v2, MavHeader};

mod death;
mod frames;

fn frame(msg: &MavMessage) -> Vec<u8> {
    serialize_v2(
        MavHeader {
            system_id: 255,
            component_id: 190,
            sequence: 0,
        },
        msg,
    )
    .unwrap()
}

fn manual_control() -> MavMessage {
    MavMessage::MANUAL_CONTROL(MANUAL_CONTROL_DATA {
        x: 0,
        y: 0,
        z: 500,
        r: 0,
        buttons: 0,
        target: 1,
    })
}

fn heartbeat() -> MavMessage {
    MavMessage::HEARTBEAT(HEARTBEAT_DATA {
        custom_mode: 0,
        mavtype: MavType::MAV_TYPE_GCS,
        autopilot: MavAutopilot::MAV_AUTOPILOT_INVALID,
        base_mode: MavModeFlag::empty(),
        system_status: MavState::MAV_STATE_ACTIVE,
        mavlink_version: 3,
    })
}

const AT: VehicleRef = VehicleRef {
    local: Some([10.0, 20.0, -5.0]),
    yaw: Some(std::f64::consts::FRAC_PI_2),
    global: Some(GlobalRef {
        lat: 47.0,
        lon: 8.0,
        alt_rel: 5.0,
        alt_msl: 905.0,
    }),
};

#[test]
fn sticks_are_dropped_and_other_frames_kept() {
    let mut data = frame(&manual_control());
    data.extend(frame(&heartbeat()));
    let out = filter(&data, &VehicleRef::default());
    assert_eq!(out.dropped, 1);
    assert!(out.gotos.is_empty());
    assert!(out.repositions.is_empty());
    assert_eq!(out.kept, frame(&heartbeat()));
}

#[test]
fn gating_needs_ados_mode_and_a_live_pilot() {
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    assert!(!link.gating(), "no pilot state yet");
    let state = rmpv::Value::Map(vec![(
        rmpv::Value::from("control_mode"),
        rmpv::Value::from("ados"),
    )]);
    link.on_state(&state);
    assert!(link.gating());
    let state = rmpv::Value::Map(vec![(
        rmpv::Value::from("control_mode"),
        rmpv::Value::from("fc_manual"),
    )]);
    link.on_state(&state);
    assert!(!link.gating(), "fc_manual passes sticks through");
}

fn pilot_state(owner: &str, armed: bool, landed: bool, class: &str) -> rmpv::Value {
    rmpv::Value::Map(
        [
            ("control_mode", rmpv::Value::from("ados")),
            ("owner", rmpv::Value::from(owner)),
            ("armed", rmpv::Value::from(armed)),
            ("landed", rmpv::Value::from(landed)),
            ("vehicle_class", rmpv::Value::from(class)),
        ]
        .into_iter()
        .map(|(k, v)| (rmpv::Value::from(k), v))
        .collect(),
    )
}

#[tokio::test]
async fn gotos_and_swarm_goals_reach_the_pilot_socket() {
    let (tx, mut rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    link.send_goto([1.0, 2.0, -3.0], None);
    link.send_swarm([0.5, 0.0, 0.0], Some(1.0));
    let goto = ados_protocol::pilot::decode_request(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(
        goto,
        ados_protocol::pilot::Request::Goto {
            n: 1.0,
            e: 2.0,
            d: -3.0,
            yaw: None
        }
    );
    let swarm = ados_protocol::pilot::decode_request(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(
        swarm,
        ados_protocol::pilot::Request::SwarmGoal {
            vn: 0.5,
            ve: 0.0,
            vd: 0.0,
            yaw: Some(1.0)
        }
    );
}

/// The pilot's answer to a swarm goal decides what the beacon may claim: a
/// refusal counts until the next accepted goal, and only while the pilot owns
/// motion.
#[test]
fn a_refused_swarm_goal_counts_until_one_is_accepted() {
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    let answer = |name: &str, ok: bool, err: Option<&str>| {
        let result = pilot::ActionResult {
            name: name.into(),
            id: None,
            ok,
            err: err.map(Into::into),
        };
        let body = pilot::encode_op("action_result", &result).unwrap();
        link.on_action_result(&pilot::peek_op(&body).unwrap().1);
        link.swarm_refusal()
    };
    let swarm = pilot::SWARM_GOAL_OP;
    assert_eq!(answer(swarm, false, Some("busy")), None, "no live pilot");
    link.on_state(&pilot_state("pilot", true, false, "multirotor"));
    assert_eq!(link.swarm_refusal(), Some(SwarmRefusal::Held));
    let held = answer(swarm, false, Some("operator_hold"));
    assert_eq!(held, Some(SwarmRefusal::Operator));
    // Another client's action says nothing about the swarm.
    assert_eq!(answer("land", true, None), Some(SwarmRefusal::Operator));
    assert_eq!(answer(swarm, true, None), None);
}

fn reposition_long() -> MavMessage {
    MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
        param1: -1.0,
        param2: 0.0,
        param3: 0.0,
        param4: f32::NAN,
        param5: 47.0001,
        param6: 8.0,
        param7: 10.0,
        command: MavCmd::MAV_CMD_DO_REPOSITION,
        target_system: 1,
        target_component: 1,
        confirmation: 0,
    })
}

fn ack_of(link: &PilotLink, r: Reposition) -> (MavHeader, MavResult) {
    let bytes = link.reposition_ack(r, 1).unwrap();
    match ados_protocol::mavlink::parse_any(&bytes).unwrap() {
        (h, MavMessage::COMMAND_ACK(a)) => {
            assert_eq!(a.command, MavCmd::MAV_CMD_DO_REPOSITION);
            (h, a.result)
        }
        other => panic!("not an ack: {other:?}"),
    }
}

/// A reposition the router takes off the FC stream gets an answer with its
/// real outcome, so the sender never times out while the aircraft moves.
#[test]
fn an_intercepted_reposition_is_answered_with_its_outcome() {
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    let out = filter(&frame(&reposition_long()), &AT);
    assert_eq!(out.gotos.len(), 1);
    let r = out.repositions[0];

    // The pilot is flying a mission: the goto takes over, accepted.
    link.on_state(&pilot_state("mission_fc", true, false, "multirotor"));
    let (h, res) = ack_of(&link, r);
    assert_eq!((h.system_id, h.component_id), (1, 1), "from the FC");
    assert_eq!(res, MavResult::MAV_RESULT_ACCEPTED);
    link.on_state(&pilot_state("skill", true, false, "multirotor"));
    assert_eq!(ack_of(&link, r).1, MavResult::MAV_RESULT_ACCEPTED);

    // On the ground or tuning the pilot ignores a goto: say so.
    link.on_state(&pilot_state("idle", true, true, "multirotor"));
    assert_eq!(
        ack_of(&link, r).1,
        MavResult::MAV_RESULT_TEMPORARILY_REJECTED
    );
    link.on_state(&pilot_state("tuning", true, false, "multirotor"));
    assert_eq!(
        ack_of(&link, r).1,
        MavResult::MAV_RESULT_TEMPORARILY_REJECTED
    );

    // No position to place the target: dropped, and the ack says it failed.
    let out = filter(&frame(&reposition_long()), &VehicleRef::default());
    assert!(out.gotos.is_empty() && out.kept.is_empty());
    assert!(!out.repositions[0].redirected);
    link.on_state(&pilot_state("pilot", true, false, "multirotor"));
    assert_eq!(
        ack_of(&link, out.repositions[0]).1,
        MavResult::MAV_RESULT_FAILED
    );
}

/// `SET_MODE` as a ground station sends it: `base_mode` is the custom-mode
/// flag (1, or 129 armed), which the typed decoder refuses, so the frame is
/// built by hand. `v2` selects the MAVLink 2 header.
fn set_mode_frame(custom_mode: u32, base_mode: u8, v2: bool) -> Vec<u8> {
    let mut payload = custom_mode.to_le_bytes().to_vec();
    payload.extend([1, base_mode]);
    let mut f = if v2 {
        vec![0xFD, payload.len() as u8, 0, 0, 0, 255, 190, 11, 0, 0]
    } else {
        vec![0xFE, payload.len() as u8, 0, 255, 190, 11]
    };
    f.extend(payload);
    f.extend([0, 0]);
    f
}

fn command_long(command: MavCmd, param1: f32, param2: f32) -> MavMessage {
    MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
        param1,
        param2,
        param3: 0.0,
        param4: 0.0,
        param5: 0.0,
        param6: 0.0,
        param7: 0.0,
        command,
        target_system: 1,
        target_component: 1,
        confirmation: 0,
    })
}

fn modes_in(data: &[u8]) -> Vec<ModeCommand> {
    let mut v = Vec::new();
    mode_commands(data, |c| v.push(c));
    v
}

/// Every way a ground station asks the FC for a mode is seen, in one write
/// with other frames around it; a mode without the custom flag is not one.
#[test]
fn client_mode_commands_are_found_in_a_write() {
    let mut data = frame(&heartbeat());
    data.extend(set_mode_frame(6, 1, true));
    data.extend(set_mode_frame(9, 129, false));
    data.extend(set_mode_frame(5, 0, true));
    data.extend(frame(&command_long(MavCmd::MAV_CMD_DO_SET_MODE, 1.0, 6.0)));
    data.extend(frame(&command_long(MavCmd::MAV_CMD_DO_SET_MODE, 0.0, 6.0)));
    data.extend(frame(&command_long(
        MavCmd::MAV_CMD_NAV_RETURN_TO_LAUNCH,
        0.0,
        0.0,
    )));
    data.extend(frame(&command_long(MavCmd::MAV_CMD_NAV_LAND, 0.0, 0.0)));
    data.extend(frame(&reposition_long()));
    assert_eq!(
        modes_in(&data),
        vec![
            ModeCommand::Custom(6),
            ModeCommand::Custom(9),
            ModeCommand::Custom(6),
            ModeCommand::Rtl,
            ModeCommand::Land,
        ]
    );
}

/// The pilot hears each client mode command as the `client.mode` feed.
#[tokio::test]
async fn client_mode_commands_reach_the_pilot_as_a_feed() {
    let (tx, mut rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::FcManual, tx);
    let mut data = set_mode_frame(6, 1, true);
    data.extend(frame(&command_long(MavCmd::MAV_CMD_NAV_LAND, 0.0, 0.0)));
    link.note_client_modes(&data);
    for want in [serde_json::json!(6), serde_json::json!("land")] {
        match ados_protocol::pilot::decode_request(&rx.recv().await.unwrap()).unwrap() {
            ados_protocol::pilot::Request::Feed { topic, payload } => {
                assert_eq!(topic, ados_protocol::pilot::CLIENT_MODE_TOPIC);
                let p = serde_json::to_value(&payload).unwrap();
                assert_eq!(p["mode"], want);
            }
            other => panic!("not a feed: {other:?}"),
        }
    }
    assert!(rx.try_recv().is_err());
}

/// While the FC flies a failsafe RTL or land, or the operator's Pause stands,
/// the pilot ignores a redirected reposition, and the sender is told so
/// instead of seeing it accepted.
#[test]
fn a_reposition_the_pilot_ignores_is_rejected() {
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    let out = filter(&frame(&reposition_long()), &AT);
    let r = out.repositions[0];
    for reason in ["fc_failsafe", "goto_held"] {
        let mut state = pilot_state("fc_mode", true, false, "multirotor");
        if let rmpv::Value::Map(m) = &mut state {
            m.push((rmpv::Value::from(reason), rmpv::Value::from(true)));
        }
        link.on_state(&state);
        assert_eq!(
            ack_of(&link, r).1,
            MavResult::MAV_RESULT_TEMPORARILY_REJECTED,
            "{reason}"
        );
    }
    // An RTL the operator chose is not a failsafe: the goto flies.
    link.on_state(&pilot_state("fc_mode", true, false, "multirotor"));
    assert_eq!(ack_of(&link, r).1, MavResult::MAV_RESULT_ACCEPTED);
}

/// The pilot's per-tick command, its stick command and the shadow planner's
/// command are onboard diagnostics: the radio downlink never carries them,
/// so they cost no aux frame space and never push the plan polyline out.
#[test]
fn the_downlink_drops_the_command_and_shadow_diagnostics() {
    let mut state = pilot_state("skill", true, false, "multirotor");
    if let rmpv::Value::Map(m) = &mut state {
        for key in ["command", "shadow", "stick"] {
            let body = rmpv::Value::Map(vec![(
                rmpv::Value::from("t_ms"),
                rmpv::Value::from(1_700_000_000_000u64),
            )]);
            m.push((rmpv::Value::from(key), body));
        }
    }
    let body = downlink_body(&state).expect("fits one frame");
    let back = rmpv::decode::read_value(&mut body.as_slice()).unwrap();
    let keys: Vec<&str> = back
        .as_map()
        .unwrap()
        .iter()
        .filter_map(|(k, _)| k.as_str())
        .collect();
    assert!(keys.contains(&"owner"), "{keys:?}");
    assert!(
        !keys.contains(&"command") && !keys.contains(&"shadow") && !keys.contains(&"stick"),
        "{keys:?}"
    );
}

/// A state that stays over one aux frame after every trim is refused with its
/// trimmed size, which the downlink logs and counts (`pilot_downlink`).
#[test]
fn an_oversized_state_is_refused_with_its_size() {
    let mut state = pilot_state("pilot", true, false, "multirotor");
    if let rmpv::Value::Map(m) = &mut state {
        m.push((
            rmpv::Value::from("hold_reason"),
            rmpv::Value::from("x".repeat(DOWNLINK_MAX_BODY)),
        ));
    }
    let bytes = downlink_body(&state).expect_err("cannot fit");
    assert!(bytes > DOWNLINK_MAX_BODY, "{bytes}");
    let stats = DownlinkStats::default();
    stats.oversize(bytes);
    stats.oversize(bytes);
    let snap = stats.snapshot();
    assert_eq!(snap["oversize_dropped"], 2);
    assert_eq!(snap["last_bytes"], bytes as u64);
    assert_eq!(snap["sent"], 0);
}

/// A state over one aux frame goes down as the fields a ground reads: the
/// onboard-only ones (`sensors`, the full profile row) stay behind before the
/// plan polyline or the readiness list is cut.
#[test]
fn an_oversized_state_goes_down_as_the_fields_a_ground_reads() {
    fn s(x: impl Into<rmpv::Value>) -> rmpv::Value {
        x.into()
    }
    let mut state = pilot_state("pilot", true, false, "multirotor");
    let plan: Vec<rmpv::Value> = (0..10)
        .map(|i| rmpv::Value::Array(vec![s(i as f64), s(-(i as f64))]))
        .collect();
    let mut limits = vec![(s("profile"), s("normal"))];
    for k in ["v_h_mps", "v_up_mps", "v_down_mps", "yaw_dps", "a_acc_mps2"] {
        limits.push((s(k), s(1.5f64)));
    }
    for k in ["jerk_mps3", "a_v_mps2", "expo_h", "stop_m", "margin_m"] {
        limits.push((s(k), s(1.5f64)));
    }
    if let rmpv::Value::Map(m) = &mut state {
        m.insert(0, (s("op"), s("state")));
        m.push((s("plan_ned"), rmpv::Value::Array(plan)));
        m.push((s("profile_limits"), rmpv::Value::Map(limits)));
        m.push((s("owner_label"), s("NOT READY · ".repeat(25))));
        m.push((s("sensors"), s("x".repeat(600))));
        let echo = vec![(s("id"), s("5f0c12aa")), (s("ok"), s(true))];
        m.push((
            s("actions"),
            rmpv::Value::Array(vec![rmpv::Value::Map(echo)]),
        ));
    }
    let mut full = Vec::new();
    rmpv::encode::write_value(&mut full, &state).unwrap();
    assert!(full.len() > DOWNLINK_MAX_BODY, "{}", full.len());

    let body = downlink_body(&state).expect("fits one frame once reduced");
    assert!(body.len() <= DOWNLINK_MAX_BODY);
    let back = rmpv::decode::read_value(&mut body.as_slice()).unwrap();
    let map = back.as_map().unwrap();
    let field = |name: &str| map.iter().find(|(k, _)| k.as_str() == Some(name));
    let text = |name: &str| field(name).and_then(|(_, v)| v.as_str());
    assert_eq!(text("op"), Some("state"));
    assert_eq!(text("owner"), Some("pilot"));
    assert!(field("sensors").is_none());
    // Without its echo the ground repeats an action the pilot has done.
    let echoes = field("actions").and_then(|(_, v)| v.as_array());
    assert_eq!(echoes.map(Vec::len), Some(1));
    let plan = field("plan_ned").and_then(|(_, v)| v.as_array());
    assert_eq!(plan.map(Vec::len), Some(10));
    let (_, limits) = field("profile_limits").unwrap();
    let limits = limits.as_map().unwrap();
    let keys: Vec<&str> = limits.iter().filter_map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["profile", "v_h_mps", "margin_m"]);
}
