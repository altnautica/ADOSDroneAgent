//! The planners as one engine that takes a job and answers it: everything a
//! job reads comes with it ([`Scene`], the plan flown so far), and everything
//! it decides goes back in the answer. The engine keeps only what makes the
//! next job cheaper or remembers the ground (the search buffers, the router's
//! tiles), so it runs wherever its jobs are run ([`super::Executor`]): in
//! place, or on a thread of its own.

use std::sync::Arc;

use ados_protocol::pilot::{AvoidState, Goal, VantageSpec};

use super::commit::{Commit, Motion};
use super::flown::Flown;
use super::route_goal::Router;
use super::traj::{Outcome, TrajGoal, TrajPlanner};
use super::{carrot, plan_committed, Bounds, Plan};
use crate::geo::V2;
use crate::obstacles::{Grid, Mover, Obstacles};
use crate::vantage::{self, VantageChoice};
use crate::world::VoxWorld;

/// What a plan is made over: the obstacle model as it was when the job was
/// sent. The grids (81,920 bytes each) and the voxel map are shared, not
/// copied: a snapshot counts two or three references up and copies the
/// scan's points (8 bytes each, a few hundred) and the movers. The control
/// loop writes its next grid into a new block only when a plan still reads
/// the last one.
#[derive(Debug, Clone)]
pub struct Scene {
    pub(super) grid: Arc<Grid>,
    /// The grid without what moves ([`Obstacles::still`]).
    pub(super) still: Arc<Grid>,
    pub(super) seen: SeenBy,
    /// The movers kept clear of.
    pub(super) movers: Vec<Mover>,
}

/// What tells seen space from unseen.
#[derive(Debug, Clone)]
pub(super) enum SeenBy {
    /// The live voxel map, at the height flown (local down, m).
    Map(VoxWorld, f32),
    /// The planar scan's walls, and where it stops seeing.
    Scan(Vec<V2>),
}

impl Scene {
    /// The obstacle model `obs` at `now_ms`, with the live 3D voxel map and
    /// the height flown when a 3D tier's map is the obstacle source.
    pub fn of(obs: &Obstacles, map: Option<(&VoxWorld, f32)>, now_ms: u64) -> Self {
        let seen = match map {
            Some((w, down)) => SeenBy::Map(w.clone(), down),
            None => {
                let walls = obs.hits(now_ms).iter().map(|h| h.ne);
                let ends = obs.horizon_near([0.0; 2], f32::INFINITY, now_ms);
                SeenBy::Scan(walls.chain(ends).collect())
            }
        };
        Self {
            grid: Arc::clone(&obs.grid),
            still: Arc::clone(obs.still()),
            seen,
            movers: obs.movers.guarded(now_ms).copied().collect(),
        }
    }
}

/// What the router's memory has to catch up with before the next plan.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Orders {
    /// The FC's local estimate stepped by this since the last job.
    pub shift: [f32; 3],
    /// The route held is for another goal.
    pub clear: bool,
}

/// One plan to make.
#[derive(Debug)]
pub struct PlanJob {
    pub scene: Scene,
    pub orders: Orders,
    /// The trajectory flown when the job was sent, and the detour held.
    pub flown: Flown,
    pub held: Commit,
    pub ask: Ask,
}

#[derive(Debug)]
pub enum Ask {
    /// The grid planner, and beside it the trajectory planner.
    Detour {
        goal: Box<Goal>,
        from: V2,
        margin: f32,
        motion: Motion,
        bounds: Bounds,
        beside: Option<Beside>,
    },
    /// The trajectory planner alone: its plan is flown.
    Trajectory(TrajGoal),
    /// A point that sees where a lost subject may be.
    Vantage {
        spec: Box<VantageSpec>,
        from: V2,
        /// Home and the geofence's radius.
        fence: (V2, f32),
        margin: f32,
        max_speed: f32,
    },
}

/// The trajectory planner beside the grid planner.
#[derive(Debug, Clone, Copy)]
pub struct Beside {
    /// `None` without a heading: nothing is planned.
    pub goal: Option<TrajGoal>,
    /// A goal the grid planner finds blocked follows the trajectory's route.
    pub follow: bool,
    pub now_ms: u64,
}

/// The answer to a [`PlanJob`].
#[derive(Debug)]
pub struct Planned {
    pub plan: Plan,
    pub flown: Flown,
    pub held: Commit,
    /// What the trajectory planner did beside the grid planner.
    pub beside: Option<Outcome>,
    pub vantage: Option<VantageChoice>,
}

#[derive(Debug)]
pub enum Work {
    Plan(Box<PlanJob>),
    /// Whether any route joins two points ([`Router::connects`]).
    Prove {
        still: Arc<Grid>,
        from: V2,
        to: V2,
        need_m: f32,
        now_ms: u64,
    },
}

#[derive(Debug)]
pub enum Answer {
    Plan(Box<Planned>),
    Proof(Option<bool>),
}

/// A numbered piece of work, timed on `clock` (ns; 0: no clock).
#[derive(Debug)]
pub struct Job {
    pub id: u64,
    pub clock: fn() -> u64,
    pub work: Work,
}

/// The answer to the job of the same number.
#[derive(Debug)]
pub struct Done {
    pub id: u64,
    /// How long the work took, ms, when the job had a clock.
    pub took_ms: Option<f32>,
    pub answer: Answer,
}

/// The planners and what they remember between jobs.
#[derive(Debug, Default)]
pub struct Engine {
    traj: TrajPlanner,
    prover: Router,
}

impl Engine {
    pub fn new() -> Self {
        Self {
            traj: TrajPlanner::new(),
            prover: Router::new(),
        }
    }

    pub fn run(&mut self, job: Job) -> Done {
        let from = (job.clock)();
        let answer = match job.work {
            Work::Plan(j) => Answer::Plan(Box::new(self.plan(*j))),
            Work::Prove {
                still,
                from,
                to,
                need_m,
                now_ms,
            } => Answer::Proof(self.prover.connects(&still, from, to, need_m, now_ms)),
        };
        let took_ms = (from != 0).then(|| (job.clock)().saturating_sub(from) as f32 / 1e6);
        Done {
            id: job.id,
            took_ms,
            answer,
        }
    }

    fn plan(&mut self, job: PlanJob) -> Planned {
        let PlanJob {
            scene,
            orders,
            mut flown,
            mut held,
            ask,
        } = job;
        self.traj.obey(orders);
        let mut done = None;
        let mut choice = None;
        let plan = match ask {
            Ask::Trajectory(g) => match self.traj.replan(&scene, &g, &mut flown) {
                Outcome::Blocked => Plan::hold(AvoidState::Blocked),
                _ => flown.view(&scene.grid, g.pos, g.now_ms),
            },
            Ask::Vantage {
                spec,
                from,
                fence,
                margin,
                max_speed,
            } => {
                let c = vantage::choose(&scene.grid, &spec, from, Some(fence), margin, max_speed);
                let plan = vantage::plan(&scene.grid, from, &c, margin);
                choice = Some(c);
                plan
            }
            Ask::Detour {
                goal,
                from,
                margin,
                motion,
                bounds,
                beside,
            } => {
                let grid = &scene.grid;
                let plan = plan_committed(grid, &goal, from, margin, motion, &mut held, bounds);
                match beside {
                    None => {
                        self.traj.forget();
                        flown.clear();
                        plan
                    }
                    Some(b) => {
                        done = Some(b.goal.map_or(Outcome::Blocked, |g| {
                            self.traj.replan(&scene, &g, &mut flown)
                        }));
                        let blocked = b.follow && plan.state == AvoidState::Blocked;
                        blocked
                            .then(|| follow_route(&flown, grid, from, margin, b.now_ms))
                            .flatten()
                            .unwrap_or(plan)
                    }
                }
            }
        };
        Planned {
            plan,
            flown,
            held,
            beside: done,
            vantage: choice,
        }
    }
}

/// A goal the grid planner found blocked: the trajectory planner's committed
/// path as the detour route, flown toward its carrot ([`carrot()`]: up to
/// [`super::LOOKAHEAD_M`] along it, nearer where the straight line would cut
/// a bend). `None` when it has none: blocked, or nothing committed (a plan
/// kept from before is dropped once what it still flies for sure meets what
/// is seen now).
fn follow_route(flown: &Flown, grid: &Grid, pos: V2, margin: f32, now_ms: u64) -> Option<Plan> {
    if matches!(flown.last, None | Some(Outcome::Blocked)) {
        return None;
    }
    let mut p = flown.view(grid, pos, now_ms);
    p.target?;
    p.target = Some(carrot(grid, &p.path, margin, None));
    p.state = AvoidState::Detour;
    Some(p)
}
