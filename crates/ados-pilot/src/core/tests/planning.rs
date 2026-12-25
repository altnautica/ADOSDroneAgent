//! Plans made beside the control loop: the tick goes on without them, flies
//! what it has, and drops an answer whose goal or map is gone.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ados_planning::PlanError;
use ados_protocol::pilot::{AvoidState, Owner, Request};
use serde_json::json;

use super::confined::ok;
use super::harness::{wall, World};
use crate::config::PlannerMode;
use crate::modes::copter;
use crate::planner::{Done, Engine, Executor, Job, Outcome};

/// Jobs wait here until the test answers them.
#[derive(Clone, Default)]
pub struct Held(Arc<Mutex<Queues>>);

#[derive(Default)]
struct Queues {
    engine: Engine,
    jobs: VecDeque<Job>,
    done: VecDeque<Done>,
}

impl Held {
    pub fn waiting(&self) -> usize {
        self.0.lock().unwrap().jobs.len()
    }

    /// Answer the oldest job.
    #[track_caller]
    pub fn answer(&self) {
        let q = &mut *self.0.lock().unwrap();
        let job = q.jobs.pop_front().expect("a job waits");
        q.done.push_back(q.engine.run(job));
    }
}

impl Executor for Held {
    fn submit(&mut self, job: Job) {
        self.0.lock().unwrap().jobs.push_back(job);
    }

    fn poll(&mut self) -> Option<Done> {
        self.0.lock().unwrap().done.pop_front()
    }
}

/// Hovering in the pilot's hold with its plans waiting for the test.
fn hovering(planner: PlannerMode) -> (World, Held) {
    let mut w = World::new();
    w.p.settings.pilot.planner = planner;
    w.fly = true;
    w.airborne(copter::LOITER);
    assert!(ok(&w.action("take_control")));
    w.run(1_000);
    let held = Held::default();
    w.p.plan_on(Box::new(held.clone()));
    (w, held)
}

fn goto(w: &mut World, n: f32, e: f32) {
    let d = w.pos[2];
    let r = w.p.on_request(Request::Goto { n, e, d, yaw: None }, w.now);
    assert_eq!(w.p.owner(), Owner::Goto, "goto refused: {r:?}");
}

/// The north velocity of the newest setpoint.
fn v_north(w: &World) -> f32 {
    w.last_setpoint().expect("a setpoint").vx
}

#[test]
fn the_tick_holds_and_goes_on_until_the_first_plan_is_there() {
    for mode in [PlannerMode::Reactive, PlannerMode::Trajectory] {
        let (mut w, held) = hovering(mode);
        let sent = w.sent.len();
        goto(&mut w, 20.0, 0.0);
        w.run(200);
        assert!(w.sent.len() >= sent + 8, "{mode:?}: setpoints went on");
        assert!(v_north(&w).abs() < 0.05, "{mode:?}: holds");
        assert_eq!(held.waiting(), 1, "{mode:?}: one plan at a time");
        let s = w.p.state(w.now);
        assert_eq!(s.avoid_state, AvoidState::Clear, "{mode:?}");
        assert_eq!(s.hold_reason, None, "{mode:?}: nothing is in the way");
        held.answer();
        w.run(1_000);
        assert!(v_north(&w) > 0.3, "{mode:?}: flies: {}", v_north(&w));
        assert_eq!(held.waiting(), 1, "{mode:?}: the next plan is asked for");
    }
}

#[test]
fn a_plan_for_another_goal_is_dropped() {
    for mode in [PlannerMode::Reactive, PlannerMode::Trajectory] {
        let (mut w, held) = hovering(mode);
        goto(&mut w, 20.0, 0.0);
        w.run(100);
        goto(&mut w, -20.0, 0.0);
        w.run(100);
        held.answer();
        w.run(200);
        assert!(v_north(&w) < 0.05, "{mode:?}: never toward the old goal");
        assert_eq!(held.waiting(), 1, "{mode:?}: the new goal's plan");
        held.answer();
        w.run(1_000);
        assert!(v_north(&w) < -0.3, "{mode:?}: {}", v_north(&w));
    }
}

#[test]
fn a_plan_outlives_neither_a_map_jump_nor_a_step_of_the_estimate() {
    type Jump = fn(&mut World);
    let jumps: [(&str, Jump); 2] = [
        ("the map jumps", |w| {
            let at = [w.pos[0], w.pos[1]];
            for x in [0.0, 5.0] {
                w.p.obstacles
                    .ingest_pose(&json!({"pose": {"t": [x, 0.0]}}), Some(at), w.now);
            }
        }),
        ("the estimate steps", |w| {
            w.pos[0] += 21.0;
        }),
    ];
    for (what, jump) in jumps {
        let (mut w, held) = hovering(PlannerMode::Reactive);
        w.fc_clock = true;
        w.run(400);
        goto(&mut w, 20.0, 0.0);
        w.run(100);
        assert_eq!(held.waiting(), 1, "{what}");
        jump(&mut w);
        w.run(100);
        held.answer();
        w.run(60);
        assert!(v_north(&w).abs() < 0.05, "{what}: the answer is not flown");
        if w.p.owner() == Owner::Goto {
            assert_eq!(held.waiting(), 1, "{what}: asked again at once");
        }
    }
}

#[test]
fn a_plan_that_never_comes_leaves_the_vehicle_on_what_is_committed() {
    let (mut w, held) = hovering(PlannerMode::Trajectory);
    goto(&mut w, 40.0, 0.0);
    w.run(120);
    held.answer();
    w.run(900);
    let flying = v_north(&w);
    assert!(flying > 0.5, "{flying}");
    w.run(500);
    assert_eq!(
        w.p.trajectory_outcome(),
        Some(Outcome::Kept(PlanError::Timeout))
    );
    assert_eq!(held.waiting(), 1, "no second job behind a stuck one");
    // The committed plan runs into its backup: a stop, not a stale run on.
    w.run(5_000);
    assert_eq!(w.p.owner(), Owner::Goto);
    assert!(v_north(&w).abs() < 0.1, "stopped: {}", v_north(&w));
    // Its answer is worth nothing by now; the next one flies on.
    held.answer();
    w.run(40);
    assert!(v_north(&w).abs() < 0.1, "{}", v_north(&w));
    held.answer();
    w.run(2_000);
    assert_eq!(w.p.owner(), Owner::Goto);
    assert!(v_north(&w) > 0.3, "{}", v_north(&w));
}

#[test]
fn a_late_plan_is_judged_by_what_is_seen_when_it_comes() {
    for mode in [PlannerMode::Reactive, PlannerMode::Trajectory] {
        let (mut w, held) = hovering(mode);
        goto(&mut w, 20.0, 0.0);
        w.run(120);
        // Asked for in the open; a wall stands across the way by the time
        // it is there.
        w.scan_ranges = wall(0, 3.0);
        w.run(400);
        held.answer();
        w.run(100);
        assert!(
            v_north(&w) < 0.05,
            "{mode:?}: flew a plan through the wall: {}",
            v_north(&w)
        );
        assert_eq!(held.waiting(), 1, "{mode:?}: asked again at once");
    }
}

#[test]
fn a_planner_that_is_always_slow_still_gets_the_vehicle_going() {
    for mode in [PlannerMode::Reactive, PlannerMode::Trajectory] {
        let (mut w, held) = hovering(mode);
        goto(&mut w, 40.0, 0.0);
        // Every answer takes 800 ms: the first plan comes too late to be
        // flown from where the vehicle still rests, the next ones are made
        // for the moment they come.
        for _ in 0..6 {
            w.run(800);
            if held.waiting() > 0 {
                held.answer();
            }
        }
        assert!(v_north(&w) > 0.3, "{mode:?}: {}", v_north(&w));
    }
}
