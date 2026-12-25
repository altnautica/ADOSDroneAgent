//! Plans that take time: the executor answers a few ticks after it was
//! asked, as a planner thread does, but the same number every run. A goto
//! round a wall still gets there outside the margin with either planner,
//! and a seed still repeats exactly.

use std::collections::VecDeque;

use ados_pilot::config::PlannerMode;
use ados_pilot::planner::{Done, Engine, Executor, Job};
use ados_protocol::pilot::{AvoidMode, Owner, Request};

use crate::metrics::{Meter, RunMetrics, REACH_M};
use crate::scenarios::launch_to_hold;
use crate::sim::Sim;

/// Answers a job on the `ticks`-th look after it was asked.
pub struct Late {
    engine: Engine,
    ticks: u32,
    jobs: VecDeque<(u32, Job)>,
}

impl Late {
    pub fn new(ticks: u32) -> Self {
        Self {
            engine: Engine::new(),
            ticks,
            jobs: VecDeque::new(),
        }
    }
}

impl Executor for Late {
    fn submit(&mut self, job: Job) {
        self.jobs.push_back((self.ticks, job));
    }

    fn poll(&mut self) -> Option<Done> {
        let (left, _) = self.jobs.front_mut()?;
        if *left > 0 {
            *left -= 1;
            return None;
        }
        let (_, job) = self.jobs.pop_front()?;
        Some(self.engine.run(job))
    }
}

const WALL_N_M: f32 = 10.0;
const GOAL_N_M: f32 = 20.0;
const TIMEOUT_MS: u64 = 60_000;

/// A goto to a goal behind a wall seen by the scanning lidar; the metrics
/// and the hash of the run's trace.
fn round_the_wall(seed: u64, planner: PlannerMode, ticks: u32) -> (RunMetrics, u64) {
    let mut s = Sim::new("late_plans", seed, |c| {
        c.pilot.planner = planner;
        c.pilot.avoid = AvoidMode::Bypass;
    });
    s.p.plan_on(Box::new(Late::new(ticks)));
    s.stand = (-5..=5)
        .map(|k| ([WALL_N_M, 0.4 * k as f32], 0.25))
        .collect();
    s.boot();
    launch_to_hold(&mut s, 4.0);
    let r = s.request(Request::Goto {
        n: GOAL_N_M,
        e: 0.0,
        d: -4.0,
        yaw: None,
    });
    assert_eq!(s.p.owner(), Owner::Goto, "goto refused: {r:?}");
    let t = s.fc.truth();
    let mut meter = Meter::new(seed, [t[0], t[1]], GOAL_N_M);
    let t0 = s.now;
    while s.now - t0 < TIMEOUT_MS {
        s.step();
        let t = s.fc.truth();
        meter.tick([t[0], t[1]], s.stand_clearance_m());
        if (t[0] - GOAL_N_M).hypot(t[1]) <= REACH_M {
            meter.reached((s.now - t0) as f32 / 1000.0);
            break;
        }
    }
    (meter.finish(), s.trace.hash())
}

#[test]
fn dst_plans_that_answer_ticks_later_still_route_round_a_wall() {
    for planner in [PlannerMode::Reactive, PlannerMode::Trajectory] {
        for ticks in [2, 5, 10] {
            for seed in crate::SEEDS {
                let (m, hash) = round_the_wall(seed, planner, ticks);
                let at = format!("{planner:?} {ticks} ticks s{seed}: {m:?}");
                eprintln!("dst late_plans {at}");
                assert!(m.success && !m.collision, "{at}");
                assert_eq!(m.margin_entries, 0, "{at}");
                if seed == 1 {
                    assert_eq!(round_the_wall(seed, planner, ticks).1, hash, "{at}");
                }
            }
        }
    }
}
