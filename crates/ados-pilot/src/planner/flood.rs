//! The grid planner's route search: one best-first flood over the clearance
//! grid from the vehicle, extended only as far as the next point asked for,
//! so the routes to every detour candidate come out of a single search.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::keepout::Bars;
use crate::geo::{self, V2};
use crate::obstacles::{Grid, CELL_M, GRID_N};

/// Within this much clearance beyond the margin a route's length costs up to
/// [`GAP_COST`] times more, metres: of two gaps the vehicle fits, the wider
/// one is preferred, and through a gap the route keeps to its middle.
pub const GAP_ROOM_M: f32 = 0.6;
/// The extra cost per metre at the margin itself ([`GAP_ROOM_M`]).
pub const GAP_COST: f32 = 1.0;
/// The extra cost per metre per metre a route strays from the one flown
/// before (up to [`PREFER_CAP_M`]): a held detour stays on the side of a
/// trunk it chose unless the other side is clearly shorter.
pub const PREFER_COST: f32 = 0.5;
pub const PREFER_CAP_M: f32 = 1.5;

/// Costs and parents of a search over the grid from one point.
pub struct Flood {
    from: V2,
    g: Vec<f32>,
    parent: Vec<u32>,
}

impl Flood {
    /// The route from the search's start to `to`, if the search reached the
    /// cell holding it.
    pub fn path(&self, grid: &Grid, to: V2) -> Option<Vec<V2>> {
        let (i, j) = grid.cell(to)?;
        let mut k = i * GRID_N + j;
        if !self.g[k].is_finite() {
            return None;
        }
        let mut path = vec![to];
        while self.parent[k] != u32::MAX {
            k = self.parent[k] as usize;
            path.push(grid.center_of(k / GRID_N, k % GRID_N));
        }
        path.pop();
        path.push(self.from);
        path.reverse();
        Some(path)
    }

    /// The route to `to`, off the grid, through the edge cell the search
    /// reached where the route's cost plus the straight distance on to `to`
    /// is least, with `to` as its last point. `None` when no edge cell was
    /// reached nearer `to` than the start.
    fn exit_toward(&self, grid: &Grid, to: V2) -> Option<Vec<V2>> {
        let last = GRID_N - 1;
        let start = geo::dist(self.from, to);
        let edge = (0..GRID_N).flat_map(|k| [(0, k), (last, k), (k, 0), (k, last)]);
        let (_, exit) = edge
            .filter_map(|(i, j)| {
                let g = self.g[i * GRID_N + j];
                let c = grid.center_of(i, j);
                let rest = geo::dist(c, to);
                (g.is_finite() && rest < start).then_some((g + rest, c))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))?;
        let mut path = self.path(grid, exit)?;
        path.push(to);
        Some(path)
    }
}

/// Distance from `p` to the polyline `path` (infinite for an empty one).
fn dist_to_path(path: &[V2], p: V2) -> f32 {
    match path {
        [] => f32::INFINITY,
        [only] => geo::dist(*only, p),
        _ => path
            .windows(2)
            .map(|w| {
                let ab = geo::sub(w[1], w[0]);
                let l2 = geo::dot(ab, ab);
                let t = if l2 > 1e-9 {
                    (geo::dot(geo::sub(p, w[0]), ab) / l2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                geo::dist(geo::add(w[0], geo::scale(ab, t)), p)
            })
            .fold(f32::INFINITY, f32::min),
    }
}

/// What entering a cell costs.
#[derive(Clone, Copy)]
enum Entry {
    /// Not worked out yet.
    New,
    Barred,
    /// Per metre of the step into it, and once.
    Costs(f32, f32),
}

/// A flood in progress over 8 neighbours; step cost
/// `len·(1 + gap) + 0.5 / max(clearance, 0.25)`, where `gap` grows to
/// [`GAP_COST`] as the clearance falls to the margin ([`GAP_ROOM_M`]), plus
/// [`PREFER_COST`] per metre of distance from `prefer` (a route flown
/// before; empty for none); the clearance counts the subject's disk. Cells
/// under `margin` clearance are blocked except near the start, and so are
/// those outside the geofence and those the narrows bar
/// ([`super::commit::Narrows::bars`]).
pub(super) struct Search<'a> {
    grid: &'a Grid,
    margin: f32,
    prefer: &'a [V2],
    bars: Bars<'a>,
    flood: Flood,
    entry: Vec<Entry>,
    open: BinaryHeap<Reverse<(u32, u16, u16)>>,
    /// Every cell reached at no more than this cost is final.
    done: f32,
}

impl<'a> Search<'a> {
    /// `None` when `from` is off the grid.
    pub fn new(
        grid: &'a Grid,
        from: V2,
        margin: f32,
        prefer: &'a [V2],
        bars: Bars<'a>,
    ) -> Option<Self> {
        let (i, j) = grid.cell(from)?;
        let n = GRID_N * GRID_N;
        let mut flood = Flood {
            from,
            g: vec![f32::INFINITY; n],
            parent: vec![u32::MAX; n],
        };
        flood.g[i * GRID_N + j] = 0.0;
        Some(Self {
            grid,
            margin,
            prefer,
            bars,
            flood,
            entry: vec![Entry::New; n],
            open: BinaryHeap::from([Reverse((ordered(0.0), i as u16, j as u16))]),
            done: -1.0,
        })
    }

    /// The route to `to`: to its cell, or for a point off the grid through
    /// the grid's edge ([`Flood::exit_toward`]).
    pub fn route(&mut self, to: V2) -> Option<Vec<V2>> {
        let cell = self.grid.cell(to);
        self.extend(cell);
        match cell {
            Some(_) => self.flood.path(self.grid, to),
            None => self.flood.exit_toward(self.grid, to),
        }
    }

    /// Flood on until the cheapest way to `to` is known, or over every
    /// reachable cell.
    fn extend(&mut self, to: Option<(usize, usize)>) {
        let to = to.map(|(i, j)| i * GRID_N + j);
        while to.is_none_or(|k| self.flood.g[k] > self.done) {
            let Some(Reverse((key, i, j))) = self.open.pop() else {
                return;
            };
            let g = self.flood.g[i as usize * GRID_N + j as usize];
            // A cell pushed again at a lower cost was already expanded.
            if key > ordered(g) {
                continue;
            }
            self.done = g;
            self.expand(i as usize, j as usize, g);
        }
    }

    fn expand(&mut self, i: usize, j: usize, g: f32) {
        for (di, dj) in [
            (-1i32, 0i32),
            (1, 0),
            (0, -1),
            (0, 1),
            (-1, -1),
            (-1, 1),
            (1, -1),
            (1, 1),
        ] {
            let (ni, nj) = (i as i32 + di, j as i32 + dj);
            if ni < 0 || nj < 0 || ni >= GRID_N as i32 || nj >= GRID_N as i32 {
                continue;
            }
            let (ni, nj) = (ni as usize, nj as usize);
            let k = ni * GRID_N + nj;
            if matches!(self.entry[k], Entry::New) {
                self.entry[k] = self.entry_of(ni, nj);
            }
            let Entry::Costs(per_m, once) = self.entry[k] else {
                continue;
            };
            let len = if di != 0 && dj != 0 {
                CELL_M * std::f32::consts::SQRT_2
            } else {
                CELL_M
            };
            let cost = g + len * per_m + once;
            if cost < self.flood.g[k] {
                self.flood.g[k] = cost;
                self.flood.parent[k] = (i * GRID_N + j) as u32;
                self.open
                    .push(Reverse((ordered(cost), ni as u16, nj as u16)));
            }
        }
    }

    fn entry_of(&self, i: usize, j: usize) -> Entry {
        let p = self.grid.center_of(i, j);
        let c = self
            .bars
            .clearance(p, self.grid.clearance_cell(i, j).unwrap_or(f32::INFINITY));
        let tight = c < self.margin && geo::dist(p, self.flood.from) >= self.margin;
        if tight
            || super::fenced(self.bars.fence, p, CELL_M)
            || self.bars.narrows.is_some_and(|n| n.bars(p, c))
        {
            return Entry::Barred;
        }
        let gap = GAP_COST * ((self.margin + GAP_ROOM_M - c) / GAP_ROOM_M).clamp(0.0, 1.0);
        let stray = if self.prefer.is_empty() {
            0.0
        } else {
            PREFER_COST * dist_to_path(self.prefer, p).min(PREFER_CAP_M)
        };
        Entry::Costs(1.0 + gap + stray, 0.5 / c.max(0.25))
    }
}

/// Every cell reachable from `from` at `margin`, in one search: routes to
/// many candidate points cost one flood.
pub fn flood(grid: &Grid, from: V2, margin: f32) -> Option<Flood> {
    let mut s = Search::new(grid, from, margin, &[], Bars::default())?;
    s.extend(None);
    Some(s.flood)
}

fn ordered(v: f32) -> u32 {
    // Non-negative floats order like their bit patterns.
    v.max(0.0).to_bits()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn len(path: &[V2]) -> f32 {
        path.windows(2).map(|w| geo::dist(w[0], w[1])).sum()
    }

    /// A yard whose one gate is on its far side: every point in it is routed
    /// to, however much of the grid that takes, and asking for a far point
    /// first changes no route.
    #[test]
    fn one_flood_routes_to_every_point_as_a_search_of_its_own_would() {
        let mut grid = Grid::default();
        grid.reset([0.0, 0.0]);
        for k in 0..=80 {
            let s = -10.0 + 0.25 * k as f32;
            grid.mark([4.0, s]);
            grid.mark([4.0 + (s + 10.0) / 2.0, -10.0]);
            grid.mark([4.0 + (s + 10.0) / 2.0, 10.0]);
            if s.abs() > 2.5 {
                grid.mark([14.0, s]);
            }
        }
        grid.transform();
        let points = [[9.0, 0.0], [9.0, 6.0], [2.0, 5.0], [-6.0, -3.0]];
        let mut shared = Search::new(&grid, [0.0, 0.0], 1.0, &[], Bars::default()).unwrap();
        for p in points {
            let together = shared.route(p).expect("reachable");
            let mut own = Search::new(&grid, [0.0, 0.0], 1.0, &[], Bars::default()).unwrap();
            let alone = own.route(p).expect("reachable");
            assert!((len(&together) - len(&alone)).abs() < 1e-3, "{p:?}");
        }
        // Into the yard is a long way round.
        assert!(len(&shared.route([9.0, 0.0]).unwrap()) > 30.0);
    }
}
