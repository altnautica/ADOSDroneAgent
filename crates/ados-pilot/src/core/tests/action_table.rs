//! Every operator action on every vehicle the pilot meets, by the exact frames
//! it sends: an ArduPlane never gets the local setpoints it drops, and a PX4
//! never gets an ArduPilot mode number.

use ados_protocol::mavlink::ardupilotmega::{
    MavAutopilot, MavCmd, MavMessage, MavType, MavVtolState, HOME_POSITION_DATA,
};
use ados_protocol::pilot::{ActionReq, ControlMode, Owner, Request};
use serde_json::{json, Value};

use super::harness::{World, FC_COMP, FC_SYS};
use crate::core::Reply;
use crate::modes::{copter, plane};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vehicle {
    Copter,
    Plane,
    VtolHover,
    VtolForward,
    Px4,
}
use Vehicle::{Copter, Plane, Px4, VtolForward, VtolHover};

const ALL: [Vehicle; 5] = [Copter, Plane, VtolHover, VtolForward, Px4];

/// PX4's `custom_mode` for AUTO.LOITER (main mode 4, sub mode 3).
const PX4_HOLD: u32 = (4 << 16) | (3 << 24);

fn world(v: Vehicle) -> World {
    let mut w = World::new();
    match v {
        Copter => {}
        Px4 => w.autopilot = MavAutopilot::MAV_AUTOPILOT_PX4,
        Plane | VtolHover | VtolForward => {
            w.mavtype = MavType::MAV_TYPE_FIXED_WING;
            for (n, x) in [
                ("FS_GCS_ENABL", 1.0),
                ("FS_LONG_TIMEOUT", 3.0),
                ("FS_LONG_ACTN", 1.0),
                ("BATT_FS_LOW_ACT", 1.0),
            ] {
                w.p.fc.params.insert(n.into(), x);
            }
        }
    }
    if matches!(v, VtolHover | VtolForward) {
        w.p.fc.params.insert("Q_ENABLE".into(), 1.0);
        w.vtol_state = if v == VtolForward {
            MavVtolState::MAV_VTOL_STATE_FW
        } else {
            MavVtolState::MAV_VTOL_STATE_MC
        };
    }
    w.yaw = std::f32::consts::FRAC_PI_2;
    let home = MavMessage::HOME_POSITION(HOME_POSITION_DATA {
        latitude: 120_000_000,
        longitude: 770_000_000,
        ..Default::default()
    });
    w.p.on_fc(FC_SYS, FC_COMP, &home, w.now);
    w
}

/// Flying in a mode of the FC's own, heading east.
fn flying(v: Vehicle) -> World {
    let mut w = world(v);
    let (mode, height) = match v {
        Copter => (copter::LOITER, 5.0),
        Plane | VtolForward => (plane::CRUISE, 100.0),
        VtolHover => (plane::QHOVER, 100.0),
        Px4 => (PX4_HOLD, 5.0),
    };
    w.airborne_at(mode, [0.0, 0.0, -height]);
    w.run(200);
    assert_eq!(w.p.owner(), Owner::FcMode, "{v:?}");
    w
}

/// Parked, disarmed, in a mode the FC boots in.
fn parked(v: Vehicle) -> World {
    let mut w = world(v);
    w.mode = match v {
        Copter => copter::LOITER,
        Plane | VtolHover | VtolForward => plane::CRUISE,
        Px4 => PX4_HOLD,
    };
    w.run(200);
    w
}

/// One frame toward the FC, as this table writes it; `None` for the pilot's
/// housekeeping (heartbeat, parameter reads).
fn frame(m: &MavMessage) -> Option<String> {
    Some(match m {
        MavMessage::HEARTBEAT(_) | MavMessage::PARAM_REQUEST_READ(_) => return None,
        MavMessage::SET_POSITION_TARGET_LOCAL_NED(_) => "setpoint".into(),
        MavMessage::COMMAND_LONG(c) => match c.command {
            MavCmd::MAV_CMD_DO_SET_MODE => {
                assert_eq!(c.param1, 1.0, "the custom-mode flag");
                format!("mode {}", c.param2)
            }
            MavCmd::MAV_CMD_COMPONENT_ARM_DISARM => match (c.param1, c.param2) {
                (1.0, 0.0) => "arm".into(),
                (0.0, 0.0) => "disarm".into(),
                (0.0, 21196.0) => "kill".into(),
                other => format!("arm? {other:?}"),
            },
            MavCmd::MAV_CMD_NAV_TAKEOFF => format!("takeoff {}", c.param7),
            other => format!("{other:?}"),
        },
        MavMessage::COMMAND_INT(c) => match c.command {
            MavCmd::MAV_CMD_GUIDED_CHANGE_HEADING => format!("heading {:.0}", c.param2),
            MavCmd::MAV_CMD_GUIDED_CHANGE_ALTITUDE => format!("altitude {:.0}", c.z),
            MavCmd::MAV_CMD_GUIDED_CHANGE_SPEED => format!("speed {:.0}", c.param2),
            other => format!("{other:?}"),
        },
        other => format!("{other:?}"),
    })
}

/// The action's answer and every frame it led to in the next 300 ms, in
/// order, repeats dropped.
fn act(w: &mut World, action: &str, args: Option<Value>) -> (Result<(), String>, Vec<String>) {
    w.sent.clear();
    let r = w.req(Request::Action(ActionReq {
        name: action.into(),
        src: "mc".into(),
        args,
        id: None,
    }));
    w.run(300);
    let mut frames: Vec<String> = Vec::new();
    for f in w.sent.iter().filter_map(frame) {
        if !frames.contains(&f) {
            frames.push(f);
        }
    }
    let Reply::Action(a) = r else {
        panic!("{action}: {r:?}");
    };
    (a.err.map_or(Ok(()), Err), frames)
}

/// What an action leads to: the frames of an ok answer, or its refusal, which
/// sends nothing.
#[derive(Debug, Clone, Copy)]
enum Want {
    Sends(&'static [&'static str]),
    Refused(&'static str),
}
use Want::{Refused, Sends};

const UNSUPPORTED: Want = Refused("firmware_unsupported");
const NOTHING: Want = Sends(&[]);
/// The plane flies on as it was going, as the pilot.
const PLANE_HOLDS: Want = Sends(&["mode 15", "heading 90", "altitude 100", "speed 15"]);
const COPTER_HOLDS: Want = Sends(&["mode 4", "setpoint"]);

fn check(start: fn(Vehicle) -> World, action: &str, args: Option<&Value>, want: [Want; 5]) {
    for (v, want) in ALL.into_iter().zip(want) {
        let mut w = start(v);
        let (answer, frames) = act(&mut w, action, args.cloned());
        let (answer_want, frames_want): (_, &[&str]) = match want {
            Sends(f) => (Ok(()), f),
            Refused(e) => (Err(e.to_owned()), &[]),
        };
        assert_eq!(answer, answer_want, "{v:?} {action} {args:?}");
        assert_eq!(frames, frames_want, "{v:?} {action} {args:?}");
    }
}

#[test]
fn every_action_in_flight_sends_exactly_these_frames() {
    let point = json!({"lat": 12.0009, "lon": 77.0, "alt_m": 6.0});
    let hold = json!({"after": "hold"});
    let airborne = Refused("airborne");
    let class = Refused("vehicle_class");
    // Copter, plane, VTOL hovering, VTOL flying forward, PX4.
    let table: &[(&str, Option<&Value>, [Want; 5])] = &[
        (
            "arm",
            None,
            [
                Refused("armed"),
                Refused("armed"),
                Refused("armed"),
                Refused("armed"),
                UNSUPPORTED,
            ],
        ),
        ("disarm", None, [Refused("not_landed"); 5]),
        ("kill", None, [Sends(&["kill"]); 5]),
        (
            "takeoff",
            None,
            [airborne, airborne, airborne, airborne, UNSUPPORTED],
        ),
        (
            "launch",
            Some(&hold),
            [airborne, airborne, airborne, airborne, UNSUPPORTED],
        ),
        (
            "land",
            None,
            [
                Sends(&["mode 9"]),
                Sends(&["mode 11"]),
                Sends(&["mode 20"]),
                Sends(&["mode 20"]),
                UNSUPPORTED,
            ],
        ),
        (
            "rth",
            None,
            [
                Sends(&["mode 21"]),
                Sends(&["mode 11"]),
                Sends(&["mode 11"]),
                Sends(&["mode 11"]),
                UNSUPPORTED,
            ],
        ),
        (
            "pause",
            None,
            [
                COPTER_HOLDS,
                PLANE_HOLDS,
                Sends(&["mode 19"]),
                Sends(&["mode 19"]),
                UNSUPPORTED,
            ],
        ),
        (
            "take_control",
            None,
            [COPTER_HOLDS, PLANE_HOLDS, class, class, UNSUPPORTED],
        ),
        (
            "goto",
            Some(&point),
            [COPTER_HOLDS, class, class, class, UNSUPPORTED],
        ),
        (
            "hand_to_fc",
            None,
            [
                Sends(&["mode 5"]),
                Sends(&["mode 12"]),
                Sends(&["mode 19"]),
                Sends(&["mode 19"]),
                UNSUPPORTED,
            ],
        ),
        (
            "vtol:fw",
            None,
            [
                class,
                class,
                Sends(&["mode 7"]),
                Sends(&["mode 7"]),
                UNSUPPORTED,
            ],
        ),
        (
            "vtol:mc",
            None,
            [
                class,
                class,
                Sends(&["mode 19"]),
                Sends(&["mode 19"]),
                UNSUPPORTED,
            ],
        ),
        (
            "resume",
            None,
            [
                Refused("nothing_paused"),
                Refused("nothing_paused"),
                Refused("nothing_paused"),
                Refused("nothing_paused"),
                UNSUPPORTED,
            ],
        ),
        (
            "mission_skip",
            None,
            [
                Refused("no_stall"),
                Refused("no_stall"),
                Refused("no_stall"),
                Refused("no_stall"),
                UNSUPPORTED,
            ],
        ),
        (
            "airframe_reset",
            None,
            [airborne, airborne, airborne, airborne, UNSUPPORTED],
        ),
        (
            "rth_cancel",
            None,
            [NOTHING, NOTHING, NOTHING, NOTHING, UNSUPPORTED],
        ),
        (
            "swarm_resume",
            None,
            [NOTHING, NOTHING, NOTHING, NOTHING, UNSUPPORTED],
        ),
        ("profile:cine", None, [NOTHING; 5]),
        ("avoid:off", None, [NOTHING; 5]),
        ("control_mode:ados", None, [NOTHING; 5]),
        ("rc_receiver:present", None, [Refused("armed"); 5]),
        ("place_class:open", None, [Refused("armed"); 5]),
    ];
    for (action, args, want) in table {
        check(flying, action, *args, *want);
    }
}

#[test]
fn every_take_off_action_sends_exactly_these_frames() {
    let hold = json!({"after": "hold"});
    let copter: Want = Sends(&["mode 4", "arm"]);
    let vtol: Want = Sends(&["mode 15", "arm"]);
    let table: &[(&str, Option<&Value>, [Want; 5])] = &[
        (
            "arm",
            None,
            [
                Sends(&["arm"]),
                Sends(&["arm"]),
                Sends(&["arm"]),
                Sends(&["arm"]),
                UNSUPPORTED,
            ],
        ),
        ("disarm", None, [Refused("disarmed"); 5]),
        ("place_class:open", None, [NOTHING; 5]),
        ("rc_receiver:present", None, [NOTHING; 5]),
        (
            "airframe_reset",
            None,
            [NOTHING, NOTHING, NOTHING, NOTHING, UNSUPPORTED],
        ),
    ];
    for (action, args, want) in table {
        check(parked, action, *args, *want);
    }
    // The frames before the FC reports the launch mode and the arm; the
    // climb after it is `a_vtol_launch_ends_in_the_fcs_own_hold`.
    for (action, args) in [("takeoff", None), ("launch", Some(&hold))] {
        for (v, want) in
            ALL.into_iter()
                .zip([copter, Sends(&["mode 13", "arm"]), vtol, vtol, UNSUPPORTED])
        {
            let mut w = parked(v);
            let (answer, frames) = act(&mut w, action, args.cloned());
            match want {
                Sends(f) => {
                    assert_eq!(answer, Ok(()), "{v:?} {action}");
                    assert!(
                        frames.len() >= f.len() && frames[..f.len()] == *f,
                        "{v:?} {action}: {frames:?}"
                    );
                }
                Refused(e) => {
                    assert_eq!(answer, Err(e.to_owned()), "{v:?} {action}");
                    assert!(frames.is_empty(), "{v:?} {action}: {frames:?}");
                }
            }
        }
    }
}

#[test]
fn a_vtol_launch_ends_in_the_fcs_own_hold() {
    let mut w = parked(VtolHover);
    let (answer, _) = act(
        &mut w,
        "launch",
        Some(json!({"after": "hold", "alt_m": 10.0})),
    );
    assert_eq!(answer, Ok(()));
    w.run(2000);
    assert_eq!(w.mode, plane::QLOITER);
    assert_eq!(w.p.owner(), Owner::FcMode);
    assert!(w.last_setpoint().is_none(), "ArduPlane drops them");
    // What would fly on the pilot's setpoints is refused before take-off.
    for args in [
        json!({"after": "skill", "skill": {"plugin_id": "p", "skill_id": "s"}}),
        json!({"after": "goto", "goto": {"n": 5.0, "e": 0.0, "d": -5.0}}),
    ] {
        let mut w = parked(VtolHover);
        let (answer, frames) = act(&mut w, "launch", Some(args));
        assert_eq!(answer, Err("vehicle_class".into()));
        assert!(frames.is_empty(), "{frames:?}");
    }
}

/// No skill, redirected reposition, swarm goal or stick flies a vehicle that
/// drops the pilot's setpoints, and no session takes its sticks.
#[test]
fn nothing_flies_setpoints_on_a_vtol_a_plane_or_px4() {
    for (v, err) in [
        (Plane, "vehicle_class"),
        (VtolHover, "vehicle_class"),
        (VtolForward, "vehicle_class"),
        (Px4, "firmware_unsupported"),
    ] {
        let mut w = flying(v);
        assert_eq!(w.lease_reply(Some(0)).err.as_deref(), Some(err), "{v:?}");
        // GUIDED commanded by a ground station: the VTOL's stays the FC's.
        if v != Px4 {
            w.mode = plane::GUIDED;
            w.run(100);
        }
        if matches!(v, VtolHover | VtolForward) {
            assert_eq!(w.p.owner(), Owner::FcMode, "{v:?}");
            w.stick([0.0, 1.0, 0.0, 0.0], 1500);
            assert!(w.p.state(w.now).input_session.is_none(), "{v:?}");
        }
        w.req(Request::Goto {
            n: 20.0,
            e: 0.0,
            d: -5.0,
            yaw: None,
        });
        w.req(Request::SwarmGoal {
            vn: 1.0,
            ve: 0.0,
            vd: 0.0,
            yaw: None,
        });
        w.run(300);
        assert!(w.last_setpoint().is_none(), "{v:?}");
        assert!(w.p.goto_held(), "{v:?}: the router answers a rejection");
    }
}

/// On PX4 the control mode in force is the FC's, whatever is configured, and
/// a lost operator link leaves the FC to its own failsafe.
#[test]
fn px4_flies_on_its_own_controls() {
    let mut w = flying(Px4);
    assert_eq!(w.p.settings.control.mode, ControlMode::Ados);
    assert_eq!(w.p.state(w.now).control_mode, ControlMode::FcManual);
    let fw = w.p.readiness(w.now);
    let fw = fw.iter().find(|r| r.id == "firmware").unwrap();
    assert!(!fw.ok, "{fw:?}");
    w.p.settings.pilot.rc_receiver = ados_protocol::pilot::RcReceiver::Absent;
    w.req(Request::Hb { src: "mc".into() });
    w.sent.clear();
    w.run(20_000);
    let frames: Vec<_> = w.sent.iter().filter_map(frame).collect();
    assert!(frames.is_empty(), "{frames:?}");
}
