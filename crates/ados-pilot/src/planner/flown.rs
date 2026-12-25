//! What the pilot flies of the trajectory planner's work: the committed
//! trajectory, how the last replan went, where to look, and the route held to
//! a far goal. The control loop reads it every tick; a replan takes a copy
//! (the plan and the route are shared) and answers with the next one.

use std::sync::Arc;

use ados_protocol::pilot::AvoidState;

use super::backup::{Committed, TrajRef};
use super::route_goal::rest_from;
use super::traj::Outcome;
use super::{decimate, Plan};
use crate::geo::{self, V2};
use crate::obstacles::Grid;

/// A plan whose path strays this far from the straight way is a detour, m.
const DETOUR_M: f32 = 0.5;

#[derive(Debug, Clone, Default)]
pub struct Flown {
    pub committed: Committed,
    /// The last replan's outcome.
    pub last: Option<Outcome>,
    /// The goal the committed plan was made for (led by its velocity).
    pub(super) aimed: Option<V2>,
    /// Where the last plan wanted to go when only the forward view turned
    /// it down, and until when: the heading to look along, so the next plan
    /// is seen.
    pub(super) look: Option<(f32, u64)>,
    /// The route held to a far goal, and the goal.
    pub(super) route: Option<(Arc<[V2]>, V2)>,
}

impl Flown {
    /// Drop the committed plan and the route (no goal to plan).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The plan answered here came too late to fly: what `old` has committed
    /// flies on.
    pub fn keep(&mut self, old: &Flown) {
        self.committed = old.committed.clone();
        self.committed.failed();
        self.aimed = old.aimed;
        self.last = Some(Outcome::Kept(ados_planning::PlanError::Timeout));
    }

    /// The route is no longer where it was (the FC's estimate stepped).
    pub fn drop_route(&mut self) {
        self.route = None;
    }

    /// The committed trajectory's reference at `now_ms`.
    pub fn sample(&self, now_ms: u64) -> Option<TrajRef> {
        self.committed.sample(now_ms)
    }

    /// The heading to look along at `now_ms`: set for a while when a plan
    /// found keeps out of everything but lies outside the forward view
    /// ([`super::TrajGoal::heading`]).
    pub fn look(&self, now_ms: u64) -> Option<f32> {
        self.look.filter(|l| now_ms < l.1).map(|l| l.0)
    }

    /// How far the route held to `goal` still runs from `from`: from `from`
    /// to its nearest point, along it, then on to `goal` (a route held short
    /// of a goal beyond the reach); `None` without a route to `goal`.
    pub fn route_remaining_m(&self, from: V2, goal: V2) -> Option<f32> {
        let (path, _) = self
            .route
            .as_ref()
            .filter(|(_, g)| geo::dist(*g, goal) < super::route_goal::REROUTE_GOAL_M)?;
        let rest = rest_from(path, from)?;
        let along: f32 = rest.windows(2).map(|w| geo::dist(w[0], w[1])).sum();
        let end = *rest.last()?;
        Some(geo::dist(from, rest[0]) + along + geo::dist(end, goal))
    }

    /// The committed plan in the grid planner's terms, for the published
    /// state and the flight code: the carrot as the target, where it comes
    /// to rest as the goal, its remaining path, a detour when the path
    /// strays from the straight way to the goal it was made for; blocked
    /// (no target) when the last replan found no route or nothing is
    /// committed.
    pub fn view(&self, grid: &Grid, pos: V2, now_ms: u64) -> Plan {
        let (Some(r), Some((rest, _))) = (self.sample(now_ms), self.committed.rest(now_ms)) else {
            return Plan::hold(AvoidState::Blocked);
        };
        let mut path = vec![pos];
        path.extend(self.committed.path(now_ms, 32));
        let path = decimate(&path, 16);
        let aim = self.aimed.unwrap_or(rest);
        let straight = |p: V2| {
            let ab = geo::sub(aim, pos);
            let l2 = geo::dot(ab, ab);
            let t = if l2 > 1e-6 {
                (geo::dot(geo::sub(p, pos), ab) / l2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            geo::dist(p, geo::add(pos, geo::scale(ab, t)))
        };
        let detour = path.iter().any(|p| straight(*p) > DETOUR_M);
        let minc = path
            .iter()
            .filter_map(|p| grid.clearance(*p))
            .fold(f32::INFINITY, f32::min);
        Plan {
            state: if detour {
                AvoidState::Detour
            } else {
                AvoidState::Clear
            },
            target: Some(r.carrot),
            goal: Some(rest),
            path,
            min_clearance: minc.is_finite().then_some(minc),
        }
    }
}
