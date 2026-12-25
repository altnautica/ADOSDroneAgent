//! The skill and goto planner (C2): keep the goal when it is clear, otherwise
//! search detour candidates on the skill's ring and route to the best
//! reachable one with a flood over the clearance grid, preferring wide gaps; a
//! chosen detour is held from one replan to the next ([`commit`]). The
//! trajectory planner ([`traj`]) flies instead under `pilot.planner =
//! trajectory`, and runs beside this one in shadow otherwise.

use ados_protocol::pilot::{AvoidState, Goal, GoalKind};

use crate::geo::{self, V2};
use crate::obstacles::{Grid, CELL_M};

mod backup;
mod carrot;
mod commit;
mod engine;
mod executor;
mod fence;
mod flood;
mod flown;
mod keep;
mod keepout;
mod map2d;
mod route_goal;
mod tile_memory;
mod traj;
mod view;
pub use backup::{Committed, TrajRef, CARROT_S};
pub(crate) use carrot::decimate;
pub use carrot::{along, carrot};
pub use commit::{
    plan_committed, Commit, Motion, Narrows, RECHOOSE_GOAL_M, RELEASE_PLANS, RELEASE_ROOM_M,
    STALL_MPS, STALL_MS, STALL_PLANS, STALL_RADIUS_M,
};
pub use engine::{Answer, Ask, Beside, Done, Engine, Job, Orders, PlanJob, Planned, Scene, Work};
pub use executor::{Executor, Inline, Worker};
pub use fence::Fence;
pub use flood::{flood, Flood, GAP_COST, GAP_ROOM_M, PREFER_CAP_M, PREFER_COST};
pub use flown::Flown;
use keepout::Bars;
pub use keepout::{Bounds, Keepout};
pub use route_goal::{RouteAsk, Router, ROUTE_REACH_M};
pub use traj::{still_clear, Outcome, TrajGoal, TrajPlanner, TRAJ_PERIOD_MS, TRAJ_ROOM_M};
pub use view::{
    sees_subject, Prediction, Sight, SubjectView, ViewAsk, ViewChoice, ViewPlanner, VIEW_PERIOD_MS,
};

/// The waypoint sits this far along the found path.
pub const LOOKAHEAD_M: f32 = 2.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub state: AvoidState,
    /// Where to fly now (goal or detour waypoint); `None` = hold.
    pub target: Option<V2>,
    /// The goal finally aimed at (candidate when detouring).
    pub goal: Option<V2>,
    /// Path polyline, at most 16 points.
    pub path: Vec<V2>,
    pub min_clearance: Option<f32>,
}

impl Plan {
    pub fn hold(state: AvoidState) -> Self {
        Self {
            state,
            target: None,
            goal: None,
            path: Vec::new(),
            min_clearance: None,
        }
    }
}

fn clearance(grid: &Grid, p: V2) -> f32 {
    grid.clearance(p).unwrap_or(f32::INFINITY)
}

/// True when every point on `a → b` keeps `margin` clearance (the first
/// `margin` metres from `a` are exempt, so a vehicle already inside the margin
/// can still back out).
pub fn segment_clear(grid: &Grid, a: V2, b: V2, margin: f32) -> bool {
    let d = geo::dist(a, b);
    let n = (d / (CELL_M / 2.0)).ceil().max(1.0) as usize;
    (0..=n).all(|k| {
        let p = geo::add(a, geo::scale(geo::sub(b, a), k as f32 / n as f32));
        geo::dist(p, a) < margin || clearance(grid, p) >= margin
    })
}

/// Where a detour candidate sits on the subject's ring, relative to the
/// goal's own point: (bearing offset, degrees; radius offset, metres). A
/// committed detour keeps its spot while the ring moves with the subject.
pub type Spot = (f32, f32);

/// Detour candidates around the subject, cheapest first: `(point, cost)`.
pub fn candidates(goal: &Goal, from: V2) -> Vec<(V2, f32)> {
    ring(goal, from, 0.0)
        .into_iter()
        .map(|(p, cost, _)| (p, cost))
        .collect()
}

/// What choosing a detour on the other side of the ring than the one held
/// costs, in the ring's cost units (one is 90° off the goal's bearing): a
/// detour chosen again keeps round the side it went, unless the other side
/// is clearly better or the only way.
pub const SIDE_SWITCH_COST: f32 = 0.5;

/// [`candidates`] with each one's [`Spot`]; those on the other side of the
/// ring than `side` (the sign of a held spot's bearing offset; 0 for none)
/// cost [`SIDE_SWITCH_COST`] more.
fn ring(goal: &Goal, from: V2, side: f32) -> Vec<(V2, f32, Spot)> {
    let Some(c) = &goal.candidates else {
        return Vec::new();
    };
    let center = c.ring_center_ne;
    let mut out = Vec::new();
    match goal.kind {
        GoalKind::Orbit => {
            for dphi in [
                10.0f32, -10.0, 20.0, -20.0, 30.0, -30.0, 40.0, -40.0, 50.0, -50.0, 60.0, -60.0,
            ] {
                for dr in [0.0f32, 2.0, -2.0] {
                    let r = c.radius_m + dr;
                    if r < 1.0 {
                        continue;
                    }
                    let b = (c.angle_deg + dphi).to_radians();
                    let p = geo::add(center, geo::scale(geo::bearing_unit(b), r));
                    out.push((p, dphi.abs() / 60.0 + dr.abs() / 2.0, (dphi, dr)));
                }
            }
        }
        _ => {
            for delta in [0.0f32, 20.0, -20.0, 40.0, -40.0, 60.0, -60.0, 90.0, -90.0] {
                for dd in [0.0f32, 2.0, 4.0] {
                    if delta == 0.0 && dd == 0.0 {
                        continue;
                    }
                    let b = (c.angle_deg + delta).to_radians();
                    let p = geo::add(center, geo::scale(geo::bearing_unit(b), c.radius_m + dd));
                    out.push((p, delta.abs() / 90.0 + dd / 4.0, (delta, dd)));
                }
            }
        }
    }
    for (_, cost, (delta, _)) in &mut out {
        if *delta * side < 0.0 {
            *cost += SIDE_SWITCH_COST;
        }
    }
    // Ties broken by distance from the vehicle.
    out.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                geo::dist(a.0, from)
                    .partial_cmp(&geo::dist(b.0, from))
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    out
}

/// Plan one goal from `from`, with no route held from before, no subject
/// kept out of and no geofence ([`plan_committed`] with a fresh [`Commit`]).
pub fn plan(grid: &Grid, goal: &Goal, from: V2, margin: f32) -> Plan {
    let motion = Motion {
        speed_mps: f32::INFINITY,
        now_ms: 0,
    };
    plan_committed(
        grid,
        goal,
        from,
        margin,
        motion,
        &mut Commit::default(),
        Bounds::default(),
    )
}

/// The straight plan to the goal's own point `target` (clearance `gc`).
fn direct(grid: &Grid, from: V2, target: V2, gc: f32) -> Plan {
    Plan {
        state: AvoidState::Clear,
        target: Some(target),
        goal: Some(target),
        path: vec![from, target],
        min_clearance: Some(gc.min(clearance(grid, from))).filter(|c| c.is_finite()),
    }
}

/// Clearance beyond the margin a detour is first routed with, metres: the
/// obstacle brake keeps its creep slack and a cell's quantisation beyond
/// the margin (0.205 m) clear of every stop path, so a route through a gap
/// it fits only at the bare margin is flown at a crawl. Only when no
/// candidate is reachable with it is the bare margin routed.
pub const ROUTE_ROOM_M: f32 = 0.25;

/// Which detour spots a route may go to.
#[derive(Debug, Clone, Copy)]
enum Choose {
    /// Only this one (a held detour, re-routed).
    Only(Spot),
    /// Any, keeping to `side` of the ring ([`ring`]).
    Any { side: f32 },
}

/// The cheapest reachable detour candidate of those `choose` allows, routed
/// from `from` with the search staying near `prefer` (the route flown
/// before; empty for none) and out of `bars` (a stall's narrows, the
/// subject, space outside the geofence), with [`ROUTE_ROOM_M`] beyond the
/// margin when any candidate is reachable with it. A candidate off the grid
/// (a subject more than half the grid away) is routed toward through the
/// grid's edge ([`flood::Search::route`]): the grid knows nothing beyond it,
/// so the way out that leaves the least straight distance still to go is
/// flown. When the narrows leave no candidate reachable, the route ignores
/// them: they never shut the only way out. The subject and the fence are
/// never ignored.
fn detour(
    grid: &Grid,
    goal: &Goal,
    from: V2,
    margin: f32,
    choose: Choose,
    prefer: &[V2],
    bars: Bars<'_>,
) -> Option<(Plan, Spot)> {
    let at = |m, b| route(grid, goal, from, m, choose, prefer, b);
    let room = margin + ROUTE_ROOM_M;
    let found = at(room, bars).or_else(|| at(margin, bars));
    let open = Bars {
        narrows: None,
        ..bars
    };
    match bars.narrows {
        Some(_) => found
            .or_else(|| at(room, open))
            .or_else(|| at(margin, open)),
        None => found,
    }
}

/// [`detour`] at one routing margin.
fn route(
    grid: &Grid,
    goal: &Goal,
    from: V2,
    margin: f32,
    choose: Choose,
    prefer: &[V2],
    bars: Bars<'_>,
) -> Option<(Plan, Spot)> {
    let subject = goal.subject_ne;
    let side = match choose {
        Choose::Only(_) => 0.0,
        Choose::Any { side } => side,
    };
    let spots = ring(goal, from, side);
    if spots.is_empty() {
        return None;
    }
    // One flood serves every candidate.
    let mut search = flood::Search::new(grid, from, margin, prefer, bars)?;
    for (cand, _, spot) in spots {
        let other = matches!(choose, Choose::Only(o) if o != spot);
        if other
            || bars.clearance(cand, clearance(grid, cand)) < margin
            || fenced(bars.fence, cand, 0.0)
        {
            continue;
        }
        if let Some(s) = subject {
            if !grid.line_of_sight(cand, s) {
                continue;
            }
        }
        if let Some(path) = search.route(cand) {
            let wp = carrot::carrot(grid, &path, margin, bars.subject);
            let minc = path
                .iter()
                .map(|p| clearance(grid, *p))
                .fold(f32::INFINITY, f32::min);
            let plan = Plan {
                state: AvoidState::Detour,
                target: Some(wp),
                goal: Some(cand),
                path: decimate(&path, 16),
                min_clearance: minc.is_finite().then_some(minc),
            };
            return Some((plan, spot));
        }
    }
    None
}

/// True when all of a square cell of `edge` m centred at `p` lies outside
/// the geofence, if there is one.
fn fenced(fence: Option<Fence>, p: V2, edge: f32) -> bool {
    fence.is_some_and(|f| f.outside(p, edge))
}

#[cfg(test)]
mod tests;
