//! What the coarse route knows of the ground round the vehicle, in 1 m
//! tiles: what the obstacle grid shows now, and what it showed of the tiles
//! it has since left. The grid reaches 16 m: without the memory a wall wider
//! than that is forgotten at one end while the vehicle looks for the other.

use std::collections::HashMap;

use ados_planning::{Cell, TileGrid};

use super::route_goal::ROUTE_REACH_M;
use super::Fence;
use crate::geo::{self, V2};
use crate::obstacles::{Grid, CELL_M, GRID_N};

/// Tile edge, m.
pub(super) const TILE_M: f32 = 1.0;
/// A clearance read this far or further from the grid's edge counts whatever
/// lies past it, m: more than any route keeps.
const EDGE_M: f32 = 3.0;
/// A tile seen from this much higher or lower says nothing about the height
/// flown, m.
const LAYER_M: f32 = 1.5;
/// A tile is remembered this long, ms.
const KEEP_MS: u64 = 300_000;
/// The memory is swept for old and far tiles this often, ms.
const SWEEP_MS: u64 = 10_000;

#[derive(Debug, Clone, Copy)]
struct Known {
    /// Clearance at the tile's centre, m.
    clear: f32,
    /// The height it was seen from (down, in the memory's own frame).
    down: f32,
    seen_ms: u64,
}

/// The tiles seen lately. They keep a frame of their own, whose origin moves
/// with every step of the FC's estimate.
#[derive(Debug, Default)]
pub(super) struct TileMemory {
    /// The memory's origin in the FC's local frame (north, east, down).
    origin: [f32; 3],
    tiles: HashMap<(i32, i32), Known>,
    swept_ms: u64,
}

impl TileMemory {
    /// The FC's local estimate stepped by `d` while the vehicle stayed put.
    pub fn shift(&mut self, d: [f32; 3]) {
        for (o, s) in self.origin.iter_mut().zip(d) {
            *o += s;
        }
    }

    fn key(&self, p: V2) -> (i32, i32) {
        let k = |i: usize| ((p[i] - self.origin[i]) / TILE_M).floor() as i32;
        (k(0), k(1))
    }

    fn corner(&self, (i, j): (i32, i32)) -> V2 {
        [
            self.origin[0] + i as f32 * TILE_M,
            self.origin[1] + j as f32 * TILE_M,
        ]
    }

    /// Remember what the grid shows from height `down`, the vehicle at
    /// `pos`. `still` is the grid without what moves: a tile the two
    /// disagree on tells only of a mover and is left as it was. A tile
    /// remembered tighter than it now reads is believed open only once
    /// `seen_free`: hidden behind something nearer, or past the sensor's
    /// range, it reads clear too.
    pub fn observe(
        &mut self,
        grid: &Grid,
        still: &Grid,
        pos: V2,
        down: f32,
        now_ms: u64,
        seen_free: impl Fn(V2) -> bool,
    ) {
        let span = GRID_N as f32 * CELL_M;
        let (lo, n) = (self.key(grid.origin), (span / TILE_M) as i32 + 1);
        let down = down - self.origin[2];
        for key in (0..n).flat_map(|i| (0..n).map(move |j| (lo.0 + i, lo.1 + j))) {
            let c = geo::add(self.corner(key), [TILE_M / 2.0; 2]);
            let Some(clear) = still.clearance(c).filter(|d| grid.clearance(c) == Some(*d)) else {
                continue;
            };
            let edge = (0..2)
                .map(|k| (c[k] - grid.origin[k]).min(grid.origin[k] + span - c[k]))
                .fold(f32::INFINITY, f32::min);
            if clear > edge && edge < EDGE_M {
                continue;
            }
            let tighter = self
                .tiles
                .get(&key)
                .is_some_and(|k| k.clear < clear && (k.down - down).abs() <= LAYER_M);
            if (tighter || clear >= EDGE_M) && !seen_free(c) {
                continue;
            }
            let known = Known {
                clear,
                down,
                seen_ms: now_ms,
            };
            self.tiles.insert(key, known);
        }
        if now_ms.saturating_sub(self.swept_ms) >= SWEEP_MS {
            self.swept_ms = now_ms;
            let at = self.key(pos);
            let reach = (2.0 * ROUTE_REACH_M / TILE_M) as u32;
            self.tiles.retain(|k, t| {
                now_ms.saturating_sub(t.seen_ms) <= KEEP_MS
                    && k.0.abs_diff(at.0) <= reach
                    && k.1.abs_diff(at.1) <= reach
            });
        }
    }

    /// The clearance remembered at the centre of the tile holding `p`, for a
    /// flight at `down`.
    fn clearance(&self, p: V2, down: f32, now_ms: u64) -> Option<f32> {
        let k = self.tiles.get(&self.key(p))?;
        let live = (k.down - (down - self.origin[2])).abs() <= LAYER_M
            && now_ms.saturating_sub(k.seen_ms) <= KEEP_MS;
        live.then_some(k.clear)
    }
}

/// The side of the straight way to a goal a route went round on: the line
/// from `a` along the unit vector `u`, and which side of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Side {
    a: V2,
    u: V2,
    sign: f32,
}

/// A route this far off the straight way goes round something, m.
const ROUND_M: f32 = 3.0;

impl Side {
    /// The side `path` goes round on its way from its start to `goal`;
    /// `None` for a path that keeps to the straight way.
    pub fn of(path: &[V2], goal: V2) -> Option<Self> {
        let a = *path.first()?;
        let way = geo::sub(goal, a);
        let len = geo::norm(way);
        if len < TILE_M {
            return None;
        }
        let line = Self {
            a,
            u: geo::scale(way, 1.0 / len),
            sign: 1.0,
        };
        let far = path
            .iter()
            .map(|p| line.off(*p))
            .max_by(|x, y| x.abs().total_cmp(&y.abs()))?;
        (far.abs() > ROUND_M).then_some(Self {
            sign: far.signum(),
            ..line
        })
    }

    /// The same side of the way from the same start to a goal that moved to
    /// `goal`.
    pub fn toward(&self, goal: V2) -> Self {
        let way = geo::sub(goal, self.a);
        let len = geo::norm(way);
        if len < TILE_M {
            return *self;
        }
        Self {
            u: geo::scale(way, 1.0 / len),
            ..*self
        }
    }

    /// How far `p` lies off the line on this side (negative on the other).
    fn off(&self, p: V2) -> f32 {
        let r = geo::sub(p, self.a);
        self.sign * (self.u[0] * r[1] - self.u[1] * r[0])
    }

    /// How far over the line a route on this side may go for a vehicle at
    /// `from`: room round the line, and the way back when it is past it.
    fn slack(&self, from: V2) -> f32 {
        ROUND_M.max(2.0 * TILE_M - self.off(from))
    }

    /// `path` keeps to this side.
    pub fn holds(&self, path: &[V2], from: V2) -> bool {
        let slack = self.slack(from);
        path.iter().all(|p| self.off(*p) >= -slack)
    }
}

/// The tiles round the vehicle: what the grid shows and what is remembered,
/// unknown beyond both.
pub(super) struct Tiles<'a> {
    pub grid: &'a Grid,
    pub memory: Option<&'a TileMemory>,
    /// The first tile's lower corner.
    pub corner: V2,
    /// The clearance a route keeps, m.
    pub need_m: f32,
    /// The vehicle: the tiles it may be leaving are passable.
    pub from: V2,
    /// The clearance the tiles round it need: no less than it has where it is,
    /// so a vehicle inside the clearance can leave and one outside never cuts
    /// in.
    pub leave_m: f32,
    pub fence: Option<Fence>,
    /// Keep to this side of the straight way.
    pub side: Option<Side>,
    /// A goal whose own tiles are judged as the vehicle's are (a route
    /// proof's), if any.
    pub to: Option<V2>,
    /// The height flown and the time, for what is remembered.
    pub down: f32,
    pub now_ms: u64,
}

impl<'a> Tiles<'a> {
    /// The reach round a vehicle at `from`, on whole tiles of the memory:
    /// the same ground is the same tile wherever the vehicle is.
    pub fn new(grid: &'a Grid, memory: Option<&'a TileMemory>, from: V2, need_m: f32) -> Self {
        let o = memory.map_or([0.0; 2], |m| [m.origin[0], m.origin[1]]);
        let own = grid.clearance(from).unwrap_or(f32::INFINITY) - CELL_M;
        let first = |k: usize| o[k] + ((from[k] - o[k]) / TILE_M).floor() * TILE_M - ROUTE_REACH_M;
        Self {
            grid,
            memory,
            corner: [first(0), first(1)],
            need_m,
            from,
            leave_m: own.min(need_m.max(TILE_M)).max(0.5 * TILE_M),
            fence: None,
            side: None,
            to: None,
            down: 0.0,
            now_ms: 0,
        }
    }

    /// The clearance known at a tile's centre `c`: the least of what shows
    /// and what is remembered.
    fn clearance(&self, c: V2) -> Option<f32> {
        let shown = self.grid.clearance(c);
        let kept = self
            .memory
            .and_then(|m| m.clearance(c, self.down, self.now_ms));
        match (shown, kept) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Nothing shown on the grid stands between `a` and `b`.
    fn sees(&self, a: V2, b: V2) -> bool {
        let d = geo::dist(a, b);
        d < CELL_M
            || self
                .grid
                .march(a, geo::scale(geo::sub(b, a), 1.0 / d), d)
                .is_none()
    }

    /// Where a route to `goal` ends: the goal, or when the 1 m tile it lies
    /// in is too tight though the goal itself keeps the clearance, the centre
    /// of the nearest tile that is not and sees it.
    pub fn landing(&self, goal: V2) -> V2 {
        /// Tiles each way that are tried.
        const NEAR: i32 = 2;
        let at = |k: usize| ((goal[k] - self.corner[k]) / TILE_M).floor() as i32;
        let (i, j) = (at(0), at(1));
        let centre = |i: i32, j: i32| {
            [
                self.corner[0] + (i as f32 + 0.5) * TILE_M,
                self.corner[1] + (j as f32 + 0.5) * TILE_M,
            ]
        };
        let roomy = self.grid.clearance(goal).is_none_or(|c| c >= self.need_m);
        if !roomy || self.at(centre(i, j)) != Cell::Occupied {
            return goal;
        }
        (-NEAR..=NEAR)
            .flat_map(|di| (-NEAR..=NEAR).map(move |dj| centre(i + di, j + dj)))
            .filter(|c| self.at(*c) != Cell::Occupied && self.sees(goal, *c))
            .min_by(|a, b| geo::dist(*a, goal).total_cmp(&geo::dist(*b, goal)))
            .unwrap_or(goal)
    }

    /// What the tile centred at `c` is.
    fn at(&self, c: V2) -> Cell {
        if super::fenced(self.fence, c, TILE_M)
            || self.side.is_some_and(|s| s.off(c) < -s.slack(self.from))
        {
            return Cell::Occupied;
        }
        if (0..2).all(|k| (c[k] - self.from[k]).abs() <= TILE_M / 2.0) {
            return Cell::Free;
        }
        // Never under a tile: a thin wall between two tile centres would
        // let the route through it. Round the vehicle, on its own side of
        // what it sees, a tile may be as tight as where it is.
        let end = |p: V2| geo::dist(c, p) <= self.need_m + TILE_M && self.sees(p, c);
        let need = if self.to.is_some_and(end) {
            0.5 * TILE_M
        } else if end(self.from) {
            self.leave_m
        } else {
            self.need_m.max(TILE_M)
        };
        match self.clearance(c) {
            Some(d) if d < need => Cell::Occupied,
            Some(_) => Cell::Free,
            None => Cell::Unknown,
        }
    }
}

impl TileGrid for Tiles<'_> {
    fn tile_m(&self) -> f32 {
        TILE_M
    }

    fn origin(&self) -> [f32; 2] {
        self.corner
    }

    fn dims(&self) -> [u32; 2] {
        [(2.0 * ROUTE_REACH_M / TILE_M) as u32; 2]
    }

    fn state(&self, ix: u32, iy: u32) -> Cell {
        self.at([
            self.corner[0] + (ix as f32 + 0.5) * TILE_M,
            self.corner[1] + (iy as f32 + 0.5) * TILE_M,
        ])
    }
}
