//! Once the operator took the vehicle, autonomy that was running before does
//! not get it back: only a skill switched on since, or `swarm_resume`.

use ados_protocol::mavlink::ardupilotmega::{MavMessage, HOME_POSITION_DATA};
use ados_protocol::pilot::{Owner, Request};
use serde_json::json;

use super::harness::{World, FC_COMP, FC_SYS};
use crate::core::{Pilot, Reply};
use crate::modes::copter;

fn ok(r: &Reply) -> bool {
    matches!(r, Reply::Action(a) if a.ok)
}

/// The swarm loop's goals at 10 Hz for `ms`.
fn swarm(w: &mut World, ms: u64) {
    for _ in 0..ms / 100 {
        w.req(Request::SwarmGoal {
            vn: 1.0,
            ve: 0.0,
            vd: 0.0,
            yaw: None,
        });
        w.run(100);
    }
}

fn reposition(w: &mut World) {
    w.req(Request::Goto {
        n: 20.0,
        e: 0.0,
        d: -5.0,
        yaw: None,
    });
    w.run(100);
}

/// A copter the swarm flies.
fn in_swarm() -> World {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    w.run(100);
    swarm(&mut w, 300);
    assert_eq!(w.p.owner(), Owner::Swarm);
    w
}

/// Each way the operator takes the vehicle.
type Take = (&'static str, fn(&mut World));
const TAKES: [Take; 6] = [
    ("pause", |w| assert!(ok(&w.action("pause")))),
    ("land", |w| assert!(ok(&w.action("land")))),
    ("take_control", |w| assert!(ok(&w.action("take_control")))),
    ("sticks", |w| {
        // Full stick for longer than the takeover asks, over a skill that
        // keeps sending its goal.
        for _ in 0..60 {
            if let Some(id) = w.p.auth.lease().map(|l| l.id) {
                w.goal(id, 10.0, 0.0);
            }
            w.input([0.0, 1.0, 0.0, 0.0]);
            w.run(20);
        }
        w.stick([0.0; 4], 700);
    }),
    ("rc loiter switch", |w| {
        w.mode = copter::LOITER;
        w.run(100);
    }),
    // Out of the return the operator asked for, by a ground station's GUIDED.
    ("rth", |w| {
        assert!(ok(&w.action("rth")));
        w.run(100);
        w.mode = copter::GUIDED;
        w.run(100);
    }),
];

#[test]
fn a_swarm_does_not_take_the_vehicle_back() {
    for (name, take) in TAKES {
        let mut w = in_swarm();
        take(&mut w);
        swarm(&mut w, 1000);
        assert_ne!(w.p.owner(), Owner::Swarm, "{name}");
        // The operator's own word gives it back, where the pilot flies.
        if w.mode != copter::GUIDED {
            continue;
        }
        assert!(ok(&w.action("swarm_resume")), "{name}");
        swarm(&mut w, 200);
        assert_eq!(w.p.owner(), Owner::Swarm, "{name}");
        // Until the operator takes it again.
        assert!(ok(&w.action("pause")), "{name}");
        swarm(&mut w, 300);
        assert_eq!(w.p.owner(), Owner::Pilot, "{name}");
    }
}

#[test]
fn a_skill_switched_on_before_does_not_take_the_vehicle_back() {
    for (name, take) in TAKES {
        let mut w = World::new();
        w.airborne(copter::GUIDED);
        w.run(100);
        let id = w.lease();
        w.goal(id, 10.0, 0.0);
        w.run(100);
        take(&mut w);
        w.run(100);
        assert_ne!(w.p.owner(), Owner::Skill, "{name}");
        for ago in [None, Some(60_000)] {
            let r = w.lease_reply(ago);
            assert_eq!(r.err.as_deref(), Some("operator_hold"), "{name} {ago:?}");
        }
        // Resuming the swarm gives the skill nothing.
        assert!(ok(&w.action("swarm_resume")), "{name}");
        let r = w.lease_reply(None);
        assert_eq!(r.err.as_deref(), Some("operator_hold"), "{name}");
        // The operator switches it on again.
        assert!(w.lease_reply(Some(0)).ok, "{name}");
        assert_eq!(w.p.owner(), Owner::Skill, "{name}");
    }
}

#[test]
fn a_disarm_clears_the_operators_hold() {
    let mut w = in_swarm();
    assert!(ok(&w.action("pause")));
    w.armed = false;
    w.landed = true;
    w.run(100);
    w.airborne(copter::GUIDED);
    w.run(100);
    assert!(w.lease_reply(None).ok, "a new flight");
}

/// The pilot started in flight does not know what the operator last did.
#[test]
fn a_pilot_started_in_flight_waits_for_the_operator() {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    w.run(100);
    let params = std::mem::take(&mut w.p.fc.params);
    w.p = Pilot::new(crate::config::Settings::default());
    w.p.fc.params = params;
    w.run(200);
    assert_eq!(w.p.owner(), Owner::Pilot);
    swarm(&mut w, 300);
    assert_eq!(w.p.owner(), Owner::Pilot);
    assert_eq!(w.lease_reply(None).err.as_deref(), Some("operator_hold"));
    assert!(w.lease_reply(Some(0)).ok);
}

/// The switch-on is stamped on the host clock; on a simulator's clock its age
/// runs at the simulator's pace.
#[test]
fn the_switch_on_is_compared_on_the_pilots_own_clock() {
    for (speed, granted) in [(None, true), (Some(4.0), false)] {
        let mut w = World::new();
        w.airborne(copter::GUIDED);
        w.run(100);
        assert!(ok(&w.action("pause")));
        w.run(200);
        w.p.sim_speed = speed;
        // 100 ms of the host's time: after the Pause, or 400 ms back.
        assert_eq!(w.lease_reply(Some(100)).ok, granted, "{speed:?}");
    }
}

/// A ground station's goto stream does not undo Pause, Land or Return; the
/// operator's next action that moves the vehicle lets it fly again.
#[test]
fn a_redirected_goto_does_not_undo_the_operators_stop() {
    for stop in ["pause", "land", "rth"] {
        let mut w = World::new();
        w.airborne(copter::GUIDED);
        w.run(100);
        reposition(&mut w);
        assert_eq!(w.p.owner(), Owner::Goto, "{stop}");
        assert!(ok(&w.action(stop)), "{stop}");
        for _ in 0..5 {
            reposition(&mut w);
            assert_ne!(w.p.owner(), Owner::Goto, "{stop}");
        }
        assert!(w.p.goto_held(), "{stop}: the router answers a rejection");
        // A setting is not a new instruction to move.
        assert!(ok(&w.action("profile:cine")), "{stop}");
        reposition(&mut w);
        assert_ne!(w.p.owner(), Owner::Goto, "{stop}");
        assert!(ok(&w.action("take_control")), "{stop}");
        reposition(&mut w);
        assert_eq!(w.p.owner(), Owner::Goto, "{stop}");
    }
}

/// Fly Here is the operator's own instruction: it flies after a Pause.
#[test]
fn the_operators_own_goto_flies_after_a_pause() {
    let mut w = World::new();
    let home = MavMessage::HOME_POSITION(HOME_POSITION_DATA {
        latitude: 120_000_000,
        longitude: 770_000_000,
        ..Default::default()
    });
    w.p.on_fc(FC_SYS, FC_COMP, &home, w.now);
    w.airborne(copter::GUIDED);
    w.run(100);
    assert!(ok(&w.action("pause")));
    let point = json!({"lat": 12.0009, "lon": 77.0, "alt_m": 6.0});
    assert!(ok(&w.action_args("goto", point)));
    w.run(100);
    assert_eq!(w.p.owner(), Owner::Goto);
}
