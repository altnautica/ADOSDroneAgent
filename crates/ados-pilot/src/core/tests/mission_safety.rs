//! What the pilot does while the FC flies on its own and something the
//! flight counts on goes away: the lidar, the battery reading, a plane's
//! landing; and the vehicles it leaves to their FC altogether.

use ados_protocol::mavlink::ardupilotmega::{
    MavCmd, MavMessage, MavResult, MavType, COMMAND_ACK_DATA,
};
use ados_protocol::pilot::{ActionReq, ControlMode, LandAction, Owner, Request, VehicleClass};
use serde_json::json;

use super::harness::World;
use crate::core::Reply;
use crate::modes::{copter, plane};

fn err(r: Reply) -> Option<String> {
    match r {
        Reply::Action(a) => a.err,
        other => panic!("{other:?}"),
    }
}

fn banner(w: &World) -> Option<String> {
    w.p.state(w.now).banner.map(|b| b.text_key)
}

fn speeds_sent(w: &World) -> Vec<f32> {
    w.sent
        .iter()
        .filter_map(|m| match m {
            MavMessage::COMMAND_LONG(c) if c.command == MavCmd::MAV_CMD_DO_CHANGE_SPEED => {
                Some(c.param2)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_mission_holds_on_a_silent_lidar_and_resumes_on_fresh_scans() {
    let mut w = World::new();
    w.airborne(copter::AUTO);
    w.mission("active", 1, 3);
    w.run(500);
    assert_eq!(w.p.owner(), Owner::MissionFc);
    w.lidar = false;
    // The last scan stays good for half a second, then a second's grace.
    w.run(1200);
    assert_eq!(w.mode, copter::AUTO, "a short gap stops nothing");
    w.run(600);
    assert_eq!(w.set_modes(copter::BRAKE), 1);
    assert_eq!(w.p.owner(), Owner::Pilot);
    let s = w.p.state(w.now);
    assert_eq!(s.hold_reason.as_deref(), Some("obstacle-data-stale"));
    assert_eq!(
        banner(&w).as_deref(),
        Some("pilot.banner.mission_blind_hold")
    );
    w.run(5000);
    assert_ne!(w.mode, copter::AUTO, "held while it sees nothing");
    w.lidar = true;
    w.run(4500);
    assert_eq!(w.mode, copter::AUTO);
    assert_eq!(w.p.owner(), Owner::MissionFc);
}

#[test]
fn a_return_slows_on_a_silent_lidar_and_flies_on() {
    let mut w = World::new();
    w.p.fc.params.insert("WP_SPD".into(), 6.0);
    w.airborne(copter::GUIDED);
    assert_eq!(err(w.action("rth")), None);
    w.run(500);
    assert_eq!(w.mode, copter::SMART_RTL);
    w.sent.clear();
    w.lidar = false;
    w.run(2000);
    assert_eq!(w.mode, copter::SMART_RTL, "the way home is not stopped");
    assert_eq!(speeds_sent(&w), [0.5]);
    assert_eq!(
        banner(&w).as_deref(),
        Some("pilot.banner.return_blind_slow")
    );
    let s = w.p.state(w.now);
    assert!(
        s.statustext.iter().any(|t| t.text.contains("Lidar")),
        "every surface lists it: {:?}",
        s.statustext
    );
    // Scans again: the FC gets its own speed back.
    w.lidar = true;
    w.run(500);
    assert_eq!(speeds_sent(&w), [0.5, 6.0]);
}

#[test]
fn avoidance_off_or_no_lidar_fitted_leaves_the_fcs_flight_alone() {
    let mut off = World::new();
    off.p.settings.pilot.avoid = ados_protocol::pilot::AvoidMode::Off;
    for mut w in [off, World::without_lidar()] {
        w.lidar = false;
        w.airborne(copter::AUTO);
        w.mission("active", 1, 3);
        w.run(4000);
        assert_eq!(w.mode, copter::AUTO);
        assert_eq!(w.p.owner(), Owner::MissionFc);
    }
}

#[test]
fn a_battery_reading_that_stops_is_unknown_and_said_once() {
    let mut w = World::new();
    w.p.settings.pilot.link_loss_s = 3600;
    w.airborne(copter::GUIDED);
    w.battery = Some(80.0);
    w.run(500);
    assert_eq!(w.p.fc.battery(w.now), Some(80.0));
    w.battery = None;
    w.run(4500);
    assert_ne!(banner(&w).as_deref(), Some("pilot.banner.battery_unknown"));
    w.run(1000);
    assert_eq!(w.p.fc.battery(w.now), None);
    assert_eq!(banner(&w).as_deref(), Some("pilot.banner.battery_unknown"));
    w.p.banner = None;
    w.run(3000);
    assert_eq!(banner(&w), None, "said once");
    // Back at a low level: the failsafe counts down as ever.
    w.battery = Some(15.0);
    w.run(200);
    assert!(w.p.state(w.now).rth_countdown_s.is_some());
    // The reading stops during the countdown: it still ends in the return.
    w.battery = None;
    w.run(10_500);
    assert_eq!(w.mode, copter::SMART_RTL);
}

#[test]
fn a_pause_or_cancel_with_no_countdown_leaves_the_low_battery_failsafe_armed() {
    for action in ["pause", "rth_cancel"] {
        let mut w = World::new();
        w.p.settings.pilot.link_loss_s = 3600;
        w.airborne(copter::GUIDED);
        w.battery = Some(80.0);
        w.run(200);
        assert_eq!(err(w.action(action)), None);
        w.battery = Some(15.0);
        w.run(200);
        assert!(
            w.p.state(w.now).rth_countdown_s.is_some(),
            "{action} switched the failsafe off"
        );
        // During the countdown it does stop it.
        assert_eq!(err(w.action(action)), None);
        w.run(12_000);
        assert_eq!(w.mode, copter::GUIDED, "{action}");
    }
}

#[test]
fn a_drained_battery_refuses_to_arm_and_to_launch() {
    let mut w = World::new();
    w.battery = Some(15.0);
    w.run(200);
    for action in ["arm", "takeoff"] {
        assert_eq!(err(w.action(action)).as_deref(), Some("battery_low"));
    }
    assert!(!w.armed);
}

fn flying_plane() -> World {
    let mut w = World::new();
    w.mavtype = MavType::MAV_TYPE_FIXED_WING;
    for (n, v) in [
        ("FS_GCS_ENABL", 1.0),
        ("FS_LONG_TIMEOUT", 3.0),
        ("FS_LONG_ACTN", 1.0),
    ] {
        w.p.fc.params.insert(n.into(), v);
    }
    w.airborne_at(plane::CRUISE, [0.0, 0.0, -100.0]);
    w.run(200);
    w
}

/// A mission of a waypoint and, with `landing`, a landing sequence.
fn plane_mission(w: &mut World, landing: bool) {
    let mut items = vec![json!({"seq": 1, "cmd": 16})];
    if landing {
        items.push(json!({"seq": 3, "cmd": 21}));
    }
    let m = super::harness::router_feed(json!({
        "armed": true,
        "mission": {"state": "active", "seq": 1, "total": items.len(), "item_reached": 0,
                    "id": null, "source": "mission_state", "age_ms": 100, "landing_seq": false,
                    "land_start": landing, "items": items},
    }));
    w.p.on_feed(crate::router_state::MISSION_TOPIC, &m, w.now);
}

fn land_start_answer(w: &mut World, result: MavResult) {
    w.inbox.push(MavMessage::COMMAND_ACK(COMMAND_ACK_DATA {
        command: MavCmd::MAV_CMD_DO_LAND_START,
        result,
    }));
}

#[test]
fn a_plane_with_no_landing_in_its_mission_returns_and_circles_and_says_so() {
    let mut w = flying_plane();
    plane_mission(&mut w, false);
    assert_eq!(w.p.state(w.now).land_action, Some(LandAction::ReturnCircle));
    assert_eq!(err(w.action("land")), None);
    w.run(1500);
    assert_eq!(w.mode, plane::RTL);
    assert_eq!(w.commands(MavCmd::MAV_CMD_DO_LAND_START, None), 0);
    assert_eq!(
        banner(&w).as_deref(),
        Some("pilot.banner.land_return_circle")
    );
}

#[test]
fn a_plane_starts_the_landing_sequence_of_its_mission() {
    let mut w = flying_plane();
    plane_mission(&mut w, true);
    assert_eq!(
        w.p.state(w.now).land_action,
        Some(LandAction::LandingSequence)
    );
    assert_eq!(err(w.action("land")), None);
    assert_eq!(w.commands(MavCmd::MAV_CMD_DO_LAND_START, None), 1);
    // The FC jumps to it and flies it in AUTO.
    land_start_answer(&mut w, MavResult::MAV_RESULT_ACCEPTED);
    w.mode = plane::AUTO;
    w.run(3000);
    assert_eq!(w.p.owner(), Owner::MissionFc);
    assert_eq!(w.set_modes(plane::RTL), 0);
}

#[test]
fn a_landing_sequence_the_fc_does_not_start_returns_home() {
    for answer in [Some(MavResult::MAV_RESULT_FAILED), None] {
        let mut w = flying_plane();
        plane_mission(&mut w, true);
        assert_eq!(err(w.action("land")), None);
        if let Some(a) = answer {
            land_start_answer(&mut w, a);
        }
        w.run(2000);
        assert_eq!(w.mode, plane::RTL, "{answer:?}");
        assert_eq!(w.p.owner(), Owner::FcMode);
        assert_eq!(
            banner(&w).as_deref(),
            Some("pilot.banner.land_return_circle")
        );
    }
}

#[test]
fn land_on_a_copter_lands() {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    assert_eq!(w.p.state(w.now).land_action, Some(LandAction::Land));
}

/// A rover, boat or submarine: nothing the pilot would fly is sent, only the
/// stop and its own settings.
#[test]
fn a_rover_a_boat_and_a_submarine_are_the_fcs_to_drive() {
    const HOLD: u32 = 4;
    for mavtype in [
        MavType::MAV_TYPE_GROUND_ROVER,
        MavType::MAV_TYPE_SURFACE_BOAT,
        MavType::MAV_TYPE_SUBMARINE,
    ] {
        let mut w = World::new();
        w.mavtype = mavtype;
        w.p.settings.pilot.rc_receiver = ados_protocol::pilot::RcReceiver::Absent;
        w.airborne_at(HOLD, [0.0, 0.0, 0.0]);
        w.run(200);
        let s = w.p.state(w.now);
        assert_eq!(s.vehicle_class, VehicleClass::Surface);
        assert_eq!(s.control_mode, ControlMode::FcManual);
        assert_eq!(s.land_action, None);
        assert!(s.surface_ops.is_empty());
        let fw = s.readiness.iter().find(|r| r.id == "firmware").unwrap();
        assert!(!fw.ok && fw.msg.contains("rovers"), "{fw:?}");
        assert!(
            !s.readiness.iter().any(|r| r.id == "fc_profile"),
            "a copter's parameters are not asked of it"
        );
        w.sent.clear();
        for action in [
            "arm",
            "takeoff",
            "launch",
            "land",
            "rth",
            "pause",
            "take_control",
            "resume",
            "hand_to_fc",
            "vtol:fw",
        ] {
            let args = json!({"after": "hold"});
            let r = err(w.req(Request::Action(ActionReq {
                name: action.into(),
                src: "mc".into(),
                args: Some(args),
                id: None,
            })));
            assert_eq!(r.as_deref(), Some("vehicle_class"), "{mavtype:?} {action}");
        }
        assert_eq!(w.lease_reply(Some(0)).err.as_deref(), Some("vehicle_class"));
        for option in ["profile:cine", "avoid:off", "control_mode:ados"] {
            assert_eq!(err(w.action(option)), None, "{mavtype:?} {option}");
        }
        // A stick, a swarm goal and a lost link send nothing either.
        w.stick([0.0, 1.0, 0.0, 0.0], 1500);
        w.run(15_000);
        let sent: Vec<_> = w
            .sent
            .iter()
            .filter(|m| {
                !matches!(
                    m,
                    MavMessage::HEARTBEAT(_) | MavMessage::PARAM_REQUEST_READ(_)
                )
            })
            .collect();
        assert!(sent.is_empty(), "{mavtype:?}: {sent:?}");
        // The stop works.
        w.req_now(Request::Action(ActionReq {
            name: "kill".into(),
            src: "mc".into(),
            args: None,
            id: None,
        }));
        assert_eq!(
            w.commands(MavCmd::MAV_CMD_COMPONENT_ARM_DISARM, Some((0, 0.0))),
            1,
            "{mavtype:?}"
        );
    }
}
