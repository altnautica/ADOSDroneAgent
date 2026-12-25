//! A goto to another height: climb first, cruise level, go down at the
//! target; and a goto sent elsewhere never flies on toward the old target.

use ados_protocol::pilot::{Owner, Request};

use super::harness::World;
use crate::config::PlannerMode;
use crate::modes::copter;
use crate::planner::Outcome;

fn goto(w: &mut World, n: f32, d: f32) {
    w.req(Request::Goto {
        n,
        e: 0.0,
        d,
        yaw: None,
    });
    assert_eq!(w.p.owner(), Owner::Goto);
}

/// Fly on until the goto arrives, the vehicle climbing and sinking at up to
/// 2 m/s; `check(north, down, setpoint down)` on every tick.
fn arrive(w: &mut World, check: impl Fn(f32, f32, f32)) {
    let end = w.now + 60_000;
    while w.p.owner() == Owner::Goto {
        assert!(w.now < end, "never arrived: {:?}", w.pos);
        w.run(20);
        let z = w.last_setpoint().unwrap().z;
        check(w.pos[0], w.pos[2], z);
        w.pos[2] += (z - w.pos[2]).clamp(-0.04, 0.04);
        w.agl = Some(-w.pos[2]);
    }
}

#[test]
fn a_goto_climbs_then_cruises_then_descends() {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    w.fly = true;
    goto(&mut w, 15.0, -9.0);
    arrive(&mut w, |n, d, _| {
        assert!(d < -8.5 || n.abs() < 0.1, "{n:.2} m on at {:.2} m up", -d);
    });
    assert!((w.pos[0] - 15.0).abs() < 1.0 && (w.pos[2] + 9.0).abs() < 1.0);
    let level = w.pos[2];
    goto(&mut w, 0.0, -4.0);
    arrive(&mut w, |n, _, z| {
        assert!(n < 2.2 || z < level + 0.1, "down to {z:.2} at {n:.2} m");
    });
    assert!(w.pos[0].abs() < 1.0 && (w.pos[2] + 4.0).abs() < 1.0);
}

#[test]
fn a_goto_sent_elsewhere_drops_the_plan_toward_the_old_target() {
    let mut w = World::new();
    w.p.settings.pilot.planner = PlannerMode::Trajectory;
    w.airborne(copter::GUIDED);
    goto(&mut w, 20.0, -5.0);
    w.run(200);
    assert_eq!(w.p.trajectory_outcome(), Some(Outcome::Committed));
    // A target that only moved on a little keeps the plan ...
    goto(&mut w, 21.0, -5.0);
    assert_eq!(w.p.trajectory_outcome(), Some(Outcome::Committed));
    // ... one behind the vehicle does not.
    goto(&mut w, -20.0, -5.0);
    assert_eq!(w.p.trajectory_outcome(), None);
}
