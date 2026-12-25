//! The periodic replan: which planner makes the plan a goal flies.

use ados_protocol::pilot::{AvoidMode, AvoidState, Goal, GoalKind, Owner};

use super::plan::inside_fence;
use crate::core::Pilot;
use crate::geo::V2;
use crate::planner;

impl Pilot {
    pub(super) fn replan(&mut self, now_ms: u64) {
        let Some(pos3) = self.pos(now_ms) else {
            return;
        };
        let pos = [pos3[0], pos3[1]];
        let margin = self.margin();
        let goal = match self.owner() {
            Owner::Skill => self.skill_goal().cloned(),
            Owner::Goto => self
                .goto
                .map(|g| Goal::new(GoalKind::Position, g, self.limits_now(now_ms).v_h)),
            _ => None,
        };
        let Some(mut goal) = goal else {
            self.drop_routes();
            self.plan = planner::Plan::hold(AvoidState::Clear);
            return;
        };
        if goal.kind == GoalKind::Vantage {
            self.drop_routes();
            self.replan_vantage(&goal, pos, margin, now_ms);
            return;
        }
        if self.settings.pilot.avoid == AvoidMode::Off {
            self.plan_straight(AvoidState::Off, pos, &goal);
            return;
        }
        // A goal past the geofence is planned to where the limits let it be
        // reached; the ways round are planned inside it.
        [goal.n, goal.e] = inside_fence(
            [goal.n, goal.e],
            self.fc.home_ne(),
            self.settings.pilot.max_dist(),
        );
        let climbing = match (self.owner(), self.goto) {
            (Owner::Goto, Some(t)) => self.goto_level(t, pos3, now_ms).1,
            _ => false,
        };
        match self.obstacle_data_state(now_ms) {
            Some(AvoidState::Stale) => {
                self.drop_routes();
                self.plan = planner::Plan::hold(AvoidState::Stale);
            }
            // No obstacle sensor: the goal flies straight, reported as such.
            Some(s) => self.plan_straight(s, pos, &goal),
            // The way is planned at the top of the climb, on what is seen
            // there.
            None if climbing => self.plan_straight(AvoidState::Clear, pos, &goal),
            None if self.traj_flies() => {
                self.held_route.clear();
                self.replan_traj(&goal, pos3, now_ms);
            }
            None => {
                let speed_mps = self
                    .fc
                    .fresh_local(now_ms)
                    .map_or(0.0, |l| l.vn.hypot(l.ve));
                let motion = planner::Motion { speed_mps, now_ms };
                let bounds = planner::Bounds {
                    subject: self.route_keepout(&goal, pos3, margin),
                    fence: Some(self.plan_fence(pos)),
                };
                let held = &mut self.held_route;
                self.plan = planner::plan_committed(
                    &self.obstacles,
                    &goal,
                    pos,
                    margin,
                    motion,
                    held,
                    bounds,
                );
                // Under avoid `bypass` the trajectory planner runs beside it
                // for a goto or a skill goal (its route when blocked); else
                // only with the shadow configured: it is a full search every
                // replan. Under `brake` a blocked goal stops and holds.
                let bypass = self.settings.pilot.avoid == AvoidMode::Bypass;
                if bypass || self.settings.pilot.planner_shadow {
                    self.shadow_traj(&goal, pos3, now_ms);
                } else {
                    self.traj.clear();
                }
                // A goto has no detour spots and a skill's may all be shut:
                // blocked, it follows the trajectory planner's route when
                // there is one.
                if bypass && self.plan.state == AvoidState::Blocked {
                    if let Some(p) = self.goto_route(pos, now_ms) {
                        self.plan = p;
                    }
                }
            }
        }
    }

    /// The straight way from `pos` to `goal`, flown as it is.
    fn plan_straight(&mut self, state: AvoidState, pos: V2, goal: &Goal) {
        self.drop_routes();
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

    /// Drop the routes both planners hold (no goal they plan, or another
    /// one).
    pub(in crate::core) fn drop_routes(&mut self) {
        self.held_route.clear();
        self.traj.clear();
    }

    /// How many times the planner changed the route it flies: straight to a
    /// detour or back, or a detour to another spot ([`planner::Commit`]).
    pub fn route_switches(&self) -> u32 {
        self.held_route.switches
    }
}
