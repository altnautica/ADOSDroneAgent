//! Land, the launch and a change of plan: Land always lands, a landing ends
//! when the operator asks for something else, and a launch ends when they take
//! over its climb. Pause on a plane holds what it was flying.

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavMessage, MavType, HOME_POSITION_DATA};
use ados_protocol::pilot::{Owner, Request};
use serde_json::json;

use super::harness::{World, FC_COMP, FC_SYS};
use crate::core::Reply;
use crate::modes::{copter, plane};

fn ok(r: &Reply) -> bool {
    matches!(r, Reply::Action(a) if a.ok)
}

fn home(w: &mut World) {
    let m = MavMessage::HOME_POSITION(HOME_POSITION_DATA {
        latitude: 120_000_000,
        longitude: 770_000_000,
        ..Default::default()
    });
    w.p.on_fc(FC_SYS, FC_COMP, &m, w.now);
}

/// A copter climbing at 3 m of a 10 m launch into the mission.
fn climbing() -> World {
    let mut w = World::new();
    w.mission("loaded", 0, 5);
    let r = w.action_args("launch", json!({"after": "mission", "alt_m": 10.0}));
    assert!(ok(&r), "{r:?}");
    let mut waited = 0;
    while w.landed && waited < 5000 {
        w.run(20);
        waited += 20;
    }
    assert!(!w.landed, "the take-off command went out");
    w.pos[2] = -3.0;
    w.agl = Some(3.0);
    w.run(200);
    assert_eq!(w.p.state(w.now).sequence.unwrap().step, "takeoff");
    w
}

/// Past the launch height, where the after-takeoff action would run.
fn climb_out(w: &mut World) {
    w.pos[2] = -10.0;
    w.agl = Some(7.9);
    w.run(1000);
}

#[test]
fn land_during_the_climb_lands_and_never_enters_auto() {
    let mut w = climbing();
    assert!(ok(&w.action("land")));
    w.run(100);
    assert_eq!(w.mode, copter::LAND);
    assert!(w.p.state(w.now).sequence.is_none(), "the launch is over");
    climb_out(&mut w);
    assert_eq!(w.set_modes(copter::AUTO), 0);
    assert_eq!(w.mode, copter::LAND);
}

#[test]
fn a_takeover_during_the_climb_ends_the_launch() {
    let takes: [fn(&mut World); 2] = [
        |w| assert!(ok(&w.action("take_control"))),
        |w| w.stick([0.0, 1.0, 0.0, 0.0], 200),
    ];
    for take in takes {
        let mut w = climbing();
        take(&mut w);
        w.run(100);
        assert_eq!(w.p.owner(), Owner::Pilot);
        climb_out(&mut w);
        assert_eq!(w.set_modes(copter::AUTO), 0);
        assert_eq!(w.p.owner(), Owner::Pilot);
    }
}

#[test]
fn land_then_fly_here_arrives_and_holds() {
    let mut w = World::new();
    home(&mut w);
    w.airborne(copter::GUIDED);
    w.run(100);
    assert!(ok(&w.action("land")));
    w.run(200);
    assert!(w.last_setpoint().unwrap().vz > 0.0, "descending");
    let point = json!({"lat": 12.0009, "lon": 77.0, "alt_m": 5.0});
    assert!(ok(&w.action_args("goto", point)));
    w.run(200);
    assert_eq!(w.p.owner(), Owner::Goto);
    let target = w.p.state(w.now).goal_ned.unwrap();
    w.pos = [target[0] as f32, target[1] as f32, -5.0];
    w.run(3000);
    assert_eq!(w.p.owner(), Owner::Pilot, "arrived");
    assert_eq!(w.set_modes(copter::LAND), 0);
    let sp = w.last_setpoint().unwrap();
    assert!(sp.vz.abs() < 0.01, "holds, at {} m/s down", sp.vz);
}

/// What is not a change of plan leaves the landing running.
#[test]
fn releasing_the_sticks_does_not_end_a_landing() {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    w.stick([0.0; 4], 700);
    assert!(ok(&w.action("land")));
    w.stick([0.0; 4], 200);
    w.req(Request::Release {
        src: "mc".into(),
        session: 1,
    });
    w.run(500);
    assert!(w.last_setpoint().unwrap().vz > 0.0, "still descending");
}

/// With no measured height over the ground, or no position, the pilot's own
/// descent cannot slow for the ground: the FC lands.
#[test]
fn land_without_a_height_or_a_position_is_the_fcs() {
    type Blind = (&'static str, fn(&mut World));
    let blind: [Blind; 2] = [
        ("height", |w| w.agl = None),
        ("position", |w| w.local = false),
    ];
    for (missing, blind) in blind {
        let mut w = World::new();
        w.airborne(copter::GUIDED);
        w.run(100);
        blind(&mut w);
        w.run(1200);
        w.sent.clear();
        assert!(ok(&w.action("land")), "{missing}");
        assert_eq!(w.set_modes(copter::LAND), 1, "{missing}");
        w.run(100);
        assert_eq!(w.mode, copter::LAND, "{missing}");
        assert_eq!(w.p.owner(), Owner::FcMode, "{missing}");
    }
}

#[test]
fn a_landing_that_loses_its_position_is_handed_to_the_fc() {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    w.run(100);
    assert!(ok(&w.action("land")));
    w.run(200);
    assert_eq!(w.set_modes(copter::LAND), 0, "the pilot descends");
    w.local = false;
    w.run(1200);
    assert_eq!(w.mode, copter::LAND);
    assert_eq!(w.p.owner(), Owner::FcMode);
}

/// The heading, height and airspeed a plane in GUIDED was sent.
fn plane_targets(w: &World) -> Vec<(MavCmd, f32)> {
    w.sent
        .iter()
        .filter_map(|m| match m {
            MavMessage::COMMAND_INT(c) => Some(match c.command {
                MavCmd::MAV_CMD_GUIDED_CHANGE_ALTITUDE => (c.command, c.z),
                _ => (c.command, c.param2.round()),
            }),
            _ => None,
        })
        .collect()
}

fn plane_at_100_m(mode: u32) -> World {
    let mut w = World::new();
    w.mavtype = MavType::MAV_TYPE_FIXED_WING;
    w.yaw = std::f32::consts::FRAC_PI_2;
    w.airborne_at(mode, [0.0, 0.0, -100.0]);
    w.run(200);
    w.sent.clear();
    w
}

#[test]
fn pause_on_a_plane_holds_its_heading_and_height() {
    let held = [
        (MavCmd::MAV_CMD_GUIDED_CHANGE_HEADING, 90.0),
        (MavCmd::MAV_CMD_GUIDED_CHANGE_ALTITUDE, 100.0),
        (MavCmd::MAV_CMD_GUIDED_CHANGE_SPEED, 15.0),
    ];
    // Flown by the pilot already, by a mode of the FC's own, or by its
    // mission, which ArduPlane cannot pause in AUTO.
    for mode in [plane::GUIDED, plane::CRUISE, plane::AUTO] {
        let mut w = plane_at_100_m(mode);
        assert!(ok(&w.action("pause")), "mode {mode}");
        w.run(500);
        assert_eq!(w.mode, plane::GUIDED, "mode {mode}");
        assert_eq!(plane_targets(&w), held, "mode {mode}");
        assert_eq!(w.commands(MavCmd::MAV_CMD_DO_PAUSE_CONTINUE, None), 0);
    }
    // The paused mission waits for Resume.
    let mut w = plane_at_100_m(plane::AUTO);
    w.mission("active", 2, 5);
    assert!(ok(&w.action("pause")));
    w.run(200);
    assert!(ok(&w.action("resume")));
    w.run(100);
    assert_eq!(w.mode, plane::AUTO);
    assert_eq!(w.p.owner(), Owner::MissionFc);
}
