//! Goals beyond the trajectory planner's window: a coarse route over 1 m
//! tiles within [`ROUTE_REACH_M`] of the vehicle ([`ados_planning::GlobalRouter`]),
//! the tiles seen now or lately known (blocked where their clearance is
//! under what the plan keeps, [`super::tile_memory`]), every other tile
//! unknown and traversable at a cost. The planner flies to a point
//! [`LOCAL_GOAL_M`] along the route; a goal with no route within the reach
//! is blocked.
//!
//! A route that goes round something keeps to its side of it: each metre
//! flown along a wide wall shows more of the wall on that side, which would
//! make the other way look shorter, and the vehicle would turn back and
//! forth before it. The other side is taken only when this one is shut or
//! costs more than [`SWITCH_RATIO`] times as much (and [`SWITCH_M`]).

use ados_planning::{needs_replan, GlobalRouter, PlanError, Route, RouteConfig};

use super::tile_memory::{Side, TileMemory, Tiles, TILE_M};
use super::Fence;
use crate::geo::{self, V2};
use crate::obstacles::Grid;

/// Half the side of the square the route may use round the vehicle, m.
pub const ROUTE_REACH_M: f32 = 200.0;
/// The local goal sits this far along the route, m: inside the grid's
/// window with room to stop.
pub const LOCAL_GOAL_M: f32 = 12.0;
/// A route is made again once its goal has moved this far, m.
const REROUTE_GOAL_M: f32 = 2.0;
/// A goal that moved less than this since the last route is still gone round
/// to on the same side, m.
const SIDE_GOAL_M: f32 = 5.0;
/// The route held to its side may cost this many times the other way ...
const SWITCH_RATIO: f32 = 2.0;
/// ... and this much more, m, before the side is given up.
const SWITCH_M: f32 = 10.0;
/// A search that found nothing is not made again this long, ms: it went
/// over every tile within the reach.
pub const NO_ROUTE_MS: u64 = 1500;
/// The farthest a route's end may lie from the vehicle, m: inside the tiles.
const FAR_M: f32 = ROUTE_REACH_M - 2.0 * TILE_M;

/// What a route is asked for.
#[derive(Debug, Clone, Copy)]
pub struct RouteAsk<'a> {
    /// What the sensors show now, movers included.
    pub grid: &'a Grid,
    pub from: V2,
    /// The height flown (local down), m.
    pub down: f32,
    pub goal: V2,
    /// The clearance kept, m.
    pub need_m: f32,
    pub fence: Option<Fence>,
    pub now_ms: u64,
}

impl RouteAsk<'_> {
    fn tiles<'t>(&'t self, memory: &'t TileMemory, side: Option<Side>) -> Tiles<'t> {
        Tiles {
            fence: self.fence,
            side,
            down: self.down,
            now_ms: self.now_ms,
            ..Tiles::new(self.grid, Some(memory), self.from, self.need_m)
        }
    }

    fn near_goal(&self, g: V2) -> bool {
        geo::dist(g, self.goal) < REROUTE_GOAL_M
    }
}

/// The route the planner holds toward a far goal.
#[derive(Debug, Default)]
pub struct Router {
    router: GlobalRouter,
    memory: TileMemory,
    held: Option<(Route, V2)>,
    /// The side the held route goes round on, and the goal it led to.
    side: Option<(Side, V2)>,
    /// A search that found no route: its goal, why, and until when it
    /// stands.
    failed: Option<(V2, PlanError, u64)>,
}

impl Router {
    pub fn new() -> Self {
        Self {
            router: GlobalRouter::new(RouteConfig::default()),
            ..Default::default()
        }
    }

    #[cfg(test)]
    pub fn with_budget(max_scan: u64) -> Self {
        Self {
            router: GlobalRouter::new(RouteConfig {
                max_scan,
                ..RouteConfig::default()
            }),
            ..Default::default()
        }
    }

    /// Drop the route (no goal to plan). What was seen stays remembered.
    pub fn clear(&mut self) {
        self.held = None;
        self.side = None;
        self.failed = None;
    }

    /// The FC's local estimate stepped by `d` while the vehicle stayed put:
    /// what is remembered moves with it, and the route is made again.
    pub fn shift(&mut self, d: [f32; 3]) {
        self.memory.shift(d);
        self.clear();
    }

    /// Remember what the grid shows round the vehicle at `pos`
    /// ([`TileMemory::observe`]).
    pub fn observe(
        &mut self,
        grid: &Grid,
        still: &Grid,
        pos: V2,
        down: f32,
        now_ms: u64,
        seen_free: impl Fn(V2) -> bool,
    ) {
        self.memory
            .observe(grid, still, pos, down, now_ms, seen_free);
    }

    /// A point [`LOCAL_GOAL_M`] along a route to the goal (held from before
    /// while it is fresh, its goal has not moved and nothing blocks it).
    /// `Err(NoPath)` when no route exists within [`ROUTE_REACH_M`];
    /// `Err(Timeout)` when the search ran out first, which proves nothing (a
    /// route from before flies on while nothing blocks it).
    pub fn local_goal(&mut self, ask: &RouteAsk<'_>) -> Result<V2, PlanError> {
        self.held = self.held.take().filter(|(_, g)| ask.near_goal(*g));
        // The held route stands at `t`: its age judged then, what blocks it
        // now.
        let stands = |s: &Self, t: u64| {
            s.held
                .as_ref()
                .is_some_and(|(r, _)| !needs_replan(r, &ask.tiles(&s.memory, None), t))
        };
        if !stands(self, ask.now_ms) {
            if let Err(e) = self.renew(ask) {
                let made = self.held.as_ref().map_or(0, |(r, _)| r.made_ms);
                if e != PlanError::Timeout || !stands(self, made) {
                    self.held = None;
                    return Err(e);
                }
            }
        }
        let (route, _) = self.held.as_ref().ok_or(PlanError::NoPath)?;
        Ok(along_from(&route.path, ask.from, LOCAL_GOAL_M))
    }

    /// Make the route again, unless a search for the same goal found none
    /// just before.
    fn renew(&mut self, ask: &RouteAsk<'_>) -> Result<(), PlanError> {
        if let Some((_, e, _)) = self
            .failed
            .filter(|f| ask.near_goal(f.0) && ask.now_ms < f.2)
        {
            return Err(e);
        }
        self.failed = None;
        match self.search(ask) {
            Ok(r) => {
                self.held = Some((r, ask.goal));
                Ok(())
            }
            Err(e) => {
                self.failed = Some((ask.goal, e, ask.now_ms + NO_ROUTE_MS));
                Err(e)
            }
        }
    }

    /// The cheapest route, or the cheapest on the side held.
    fn search(&mut self, ask: &RouteAsk<'_>) -> Result<Route, PlanError> {
        // The goal held inside the reach.
        let goal = geo::add(
            ask.from,
            geo::clamp_len(geo::sub(ask.goal, ask.from), FAR_M),
        );
        let side = self
            .side
            .take()
            .filter(|(_, g)| geo::dist(*g, ask.goal) < SIDE_GOAL_M)
            .map(|(s, _)| s.toward(ask.goal));
        let any = ask.tiles(&self.memory, None);
        let end = any.landing(goal);
        let mut route = self.router.route(&any, ask.from, end, ask.now_ms)?;
        let mut kept = side.filter(|s| s.holds(&route.path, ask.from));
        if let (Some(s), None) = (side, kept) {
            let own = ask.tiles(&self.memory, side);
            let most = SWITCH_RATIO * route.cost + SWITCH_M;
            if let Ok(r) = self.router.route(&own, ask.from, end, ask.now_ms) {
                if r.cost <= most {
                    route = r;
                    kept = Some(s);
                }
            }
        }
        if end != goal {
            route.path.push(goal);
        }
        // Past what it went round, a route has no side left.
        self.side = Side::of(&route.path, goal).map(|new| (kept.unwrap_or(new), ask.goal));
        Ok(route)
    }

    /// How far the held route to `goal` still runs from `from`: from
    /// `from` to its nearest point, along it, then on to `goal` (a route
    /// held short of a goal beyond the reach); `None` without a route to
    /// `goal`.
    pub fn remaining_m(&self, from: V2, goal: V2) -> Option<f32> {
        let (route, _) = self
            .held
            .as_ref()
            .filter(|(_, g)| geo::dist(*g, goal) < REROUTE_GOAL_M)?;
        let rest = rest_from(&route.path, from)?;
        let along: f32 = rest.windows(2).map(|w| geo::dist(w[0], w[1])).sum();
        let end = *rest.last()?;
        Some(geo::dist(from, rest[0]) + along + geo::dist(end, goal))
    }

    /// Whether any route joins `from` to `goal` through tiles of `grid`
    /// keeping `need_m` (unknown tiles passable at a cost; the tiles round
    /// both ends judged as the vehicle's are): `Some(true)` a route,
    /// `Some(false)` the search ended without one (a proof), `None` nothing
    /// proven (a goal beyond [`ROUTE_REACH_M`], or a search out of budget).
    /// Only what shows now counts, not what is remembered; the held route is
    /// untouched.
    pub fn connects(
        &mut self,
        grid: &Grid,
        from: V2,
        goal: V2,
        need_m: f32,
        now_ms: u64,
    ) -> Option<bool> {
        if geo::dist(from, goal) > FAR_M {
            return None;
        }
        let tiles = Tiles {
            to: Some(goal),
            leave_m: 0.5 * TILE_M,
            ..Tiles::new(grid, None, from, need_m)
        };
        match self.router.route(&tiles, from, goal, now_ms) {
            Ok(_) => Some(true),
            Err(PlanError::NoPath) => Some(false),
            Err(_) => None,
        }
    }
}

/// `path` on from its point nearest `from` (that point first); `None` for
/// a path of fewer than two points.
fn rest_from(path: &[V2], from: V2) -> Option<Vec<V2>> {
    let mut best = (f32::INFINITY, 0usize, 0.0f32);
    for (k, w) in path.windows(2).enumerate() {
        let ab = geo::sub(w[1], w[0]);
        let l2 = geo::dot(ab, ab);
        let t = if l2 > 1e-9 {
            (geo::dot(geo::sub(from, w[0]), ab) / l2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let d = geo::dist(geo::add(w[0], geo::scale(ab, t)), from);
        if d < best.0 {
            best = (d, k, t);
        }
    }
    let (_, k, t) = best;
    let w = path.get(k..k + 2)?;
    let start = geo::add(w[0], geo::scale(geo::sub(w[1], w[0]), t));
    let mut rest = vec![start];
    rest.extend_from_slice(&path[k + 1..]);
    Some(rest)
}

/// The point `dist` along `path` past the point of it nearest `from`.
fn along_from(path: &[V2], from: V2, dist: f32) -> V2 {
    match rest_from(path, from) {
        Some(rest) => super::along(&rest, dist),
        None => *path.last().unwrap_or(&from),
    }
}

#[cfg(test)]
mod tests;
