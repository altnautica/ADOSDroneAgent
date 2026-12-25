//! The periodic replan: which planner is asked for the plan a goal flies.

use ados_protocol::pilot::{AvoidMode, AvoidState, Goal, GoalKind, Owner};

use super::plan::inside_fence;
use crate::core::Pilot;
use crate::geo::V2;
use crate::obstacles::CELL_M;
use crate::planner::{self, Ask, Beside, PlanJob, Planned, Scene};

impl Pilot {
    /// The goal the planners plan now: a skill's, or the goto's target, held
    /// to the geofence (a goal past it is planned to where the limits let it
    /// be reached; the ways round are planned inside it).
    pub(super) fn planned_goal(&self, now_ms: u64) -> Option<Goal> {
        let mut goal = match self.owner() {
            Owner::Skill => self.skill_goal().cloned(),
            Owner::Goto => self
                .goto
                .map(|g| Goal::new(GoalKind::Position, g, self.limits_now(now_ms).v_h)),
            _ => None,
        }?;
        if goal.kind != GoalKind::Vantage && self.settings.pilot.avoid != AvoidMode::Off {
            [goal.n, goal.e] = inside_fence(
                [goal.n, goal.e],
                self.fc.home_ne(),
                self.settings.pilot.max_dist(),
            );
        }
        Some(goal)
    }

    pub(super) fn replan(&mut self, now_ms: u64) {
        self.plans.due = false;
        let Some(pos3) = self.pos(now_ms) else {
            return;
        };
        let pos = [pos3[0], pos3[1]];
        let Some(goal) = self.planned_goal(now_ms) else {
            self.plans.drop_routes();
            self.plan = planner::Plan::hold(AvoidState::Clear);
            return;
        };
        if goal.kind == GoalKind::Vantage {
            if let Some(ask) = self.vantage_ask(&goal, pos, now_ms) {
                self.ask_plan(&goal, ask, now_ms, 0);
            }
            return;
        }
        if self.settings.pilot.avoid == AvoidMode::Off {
            self.plan_straight(AvoidState::Off, pos, &goal);
            return;
        }
        let lead_ms = self.plans.lead_ms();
        let climbing = match (self.owner(), self.goto) {
            (Owner::Goto, Some(t)) => self.goto_level(t, pos3, now_ms).1,
            _ => false,
        };
        match self.obstacle_data_state(now_ms) {
            Some(AvoidState::Stale) => {
                self.plans.drop_routes();
                self.plan = planner::Plan::hold(AvoidState::Stale);
            }
            // No obstacle sensor: the goal flies straight, reported as such.
            Some(s) => self.plan_straight(s, pos, &goal),
            // The way is planned at the top of the climb, on what is seen
            // there.
            None if climbing => self.plan_straight(AvoidState::Clear, pos, &goal),
            None if self.traj_flies() => match self.traj_goal(&goal, pos3, now_ms, lead_ms) {
                Some(g) => {
                    self.plans.held.clear();
                    self.ask_plan(&goal, Ask::Trajectory(g), now_ms, lead_ms);
                }
                // Without a heading there is no plan: nothing flies.
                None => self.plan = planner::Plan::hold(AvoidState::Blocked),
            },
            None => {
                let ask = self.detour_ask(&goal, pos3, now_ms, lead_ms);
                self.ask_plan(&goal, ask, now_ms, lead_ms);
            }
        }
    }

    /// The grid planner's job for `goal`. Under avoid `bypass` the trajectory
    /// planner runs beside it for a goto or a skill goal, which follow its
    /// route when blocked (a goto has no detour spots and a skill's may all
    /// be shut); else only with the shadow configured: it is a full search
    /// every replan. Under `brake` a blocked goal stops and holds.
    /// Planned from where the vehicle, and to where the goal, will be when
    /// the answer is due.
    fn detour_ask(&self, goal: &Goal, pos: [f32; 3], now_ms: u64, lead_ms: u64) -> Ask {
        let lead_s = lead_ms as f32 / 1000.0;
        let margin = self.margin();
        let vel = self
            .fc
            .fresh_local(now_ms)
            .map_or([0.0; 2], |l| [l.vn, l.ve]);
        let speed_mps = vel[0].hypot(vel[1]);
        let from = [pos[0] + vel[0] * lead_s, pos[1] + vel[1] * lead_s];
        let mut then = goal.clone();
        then.n += goal.vn * lead_s;
        then.e += goal.ve * lead_s;
        let follow = self.settings.pilot.avoid == AvoidMode::Bypass;
        let beside = follow || self.settings.pilot.planner_shadow;
        Ask::Detour {
            goal: Box::new(then),
            from,
            margin,
            motion: planner::Motion {
                speed_mps,
                now_ms: now_ms + lead_ms,
            },
            bounds: planner::Bounds {
                subject: self.route_keepout(goal, pos, margin),
                fence: Some(self.plan_fence(from)),
            },
            beside: beside.then(|| Beside {
                goal: self.traj_goal(goal, pos, now_ms, lead_ms),
                follow,
                now_ms: now_ms + lead_ms,
            }),
        }
    }

    /// Send `ask` for `goal`, its plan to start `lead_ms` from now, and fly the
    /// answer if it is there at once. With a plan still under way it waits
    /// for the next tick. Until the first plan for a new goal is there the
    /// vehicle holds: what it flew led elsewhere.
    fn ask_plan(&mut self, goal: &Goal, ask: Ask, now_ms: u64, lead_ms: u64) {
        let purpose = self.purpose(goal.kind);
        if self.plans.busy() {
            self.plans.due = true;
        } else {
            let job = PlanJob {
                scene: self.scene(now_ms),
                orders: self.plans.take_orders(),
                flown: self.plans.flown.clone(),
                held: self.plans.held.clone(),
                ask,
            };
            self.plans
                .ask(self.mono_ns, purpose, goal, job, now_ms, now_ms + lead_ms);
            self.take_plans(now_ms);
        }
        if self.plans.awaits(purpose) {
            self.plan = planner::Plan {
                goal: Some([goal.n, goal.e]),
                ..planner::Plan::hold(AvoidState::Clear)
            };
        }
    }

    /// What is seen now, for a planner.
    pub(super) fn scene(&self, now_ms: u64) -> Scene {
        let map = self.world.live_3d(now_ms).then(|| {
            let down = self.pos(now_ms).map_or(0.0, |p| p[2]);
            (&self.world, down)
        });
        Scene::of(&self.obstacles, map, now_ms)
    }

    /// Judge a grid plan that took time to make by now: something seen since
    /// stands on the straight way to its point. The plan flown stays, if its
    /// own way is open. (From inside an occupied cell every way is shut, and
    /// the planner's way out is taken as it is.)
    pub(super) fn join_route(&mut self, p: &mut Planned, now_ms: u64) {
        let Some(pos) = self.pos_ne(now_ms) else {
            return;
        };
        let grid = &self.obstacles.grid;
        let open = |plan: &planner::Plan| {
            plan.target.is_none_or(|t| grid.line_of_sight(pos, t))
                || grid.clearance(pos).is_none_or(|c| c <= CELL_M)
        };
        if open(&p.plan) {
            return;
        }
        p.plan = if open(&self.plan) {
            self.plan.clone()
        } else {
            planner::Plan::hold(AvoidState::Blocked)
        };
        p.held = self.plans.held.clone();
        p.vantage = None;
        self.plans.due = true;
    }

    /// The vehicle holds only until the first plan for its goal is there.
    pub(super) fn awaits_plan(&self, now_ms: u64) -> bool {
        self.plans.busy()
            && self.plan.target.is_none()
            && self.plan.state == AvoidState::Clear
            && self
                .planned_goal(now_ms)
                .is_some_and(|g| self.plans.awaits(self.purpose(g.kind)))
    }

    /// The straight way from `pos` to `goal`, flown as it is.
    fn plan_straight(&mut self, state: AvoidState, pos: V2, goal: &Goal) {
        self.plans.drop_routes();
        let t = [goal.n, goal.e];
        self.plan = planner::Plan {
            state,
            target: Some(t),
            goal: Some(t),
            path: vec![pos, t],
            min_clearance: None,
        };
    }

    /// The geofence the planners keep a vehicle at `pos` inside.
    pub(super) fn plan_fence(&self, pos: V2) -> planner::Fence {
        planner::Fence::new(self.fc.home_ne(), self.settings.pilot.max_dist(), pos)
    }

    /// How many times the planner changed the route it flies: straight to a
    /// detour or back, or a detour to another spot ([`planner::Commit`]).
    pub fn route_switches(&self) -> u32 {
        self.plans.held.switches
    }
}
