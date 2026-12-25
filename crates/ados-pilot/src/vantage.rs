//! Vantage choice for a lost subject: a reachable point, clear of obstacles
//! and within the search bound, that sees as much of the predicted
//! position's uncertainty ellipse (and the skill's other hypotheses) as
//! possible, around trunks and past corners.

use ados_protocol::pilot::{AvoidState, VantageSpec};

use crate::geo::{self, V2};
use crate::obstacles::{Grid, CELL_M, GRID_N};
use crate::planner;

/// Wider than this along the blocking surface is a wall or a corner, else a
/// trunk or a column.
pub const NARROW_OCCLUDER_M: f32 = 1.5;
/// Ring candidates are this many degrees apart.
const RING_STEP_DEG: f32 = 15.0;
/// A prediction inside an obstacle moves at most this far to free space.
pub const SNAP_MAX_M: f32 = 2.0;
/// Free space a snapped prediction keeps.
pub const SNAP_MARGIN_M: f32 = 0.3;
/// Seconds of flight one unit of lost coverage is worth.
const COVERAGE_WEIGHT_S: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Occluder {
    pub ne: V2,
    pub width_m: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VantageChoice {
    /// Where to look from; `None` when no reachable point in the bound sees
    /// any sample.
    pub point: Option<V2>,
    /// Fraction of the samples in line of sight from `point` (0..1).
    pub coverage: f32,
    /// What hides the prediction from the vehicle now.
    pub occluder: Option<Occluder>,
    /// The route from the vehicle to `point`.
    pub path: Vec<V2>,
}

/// The ellipse centre and 8 points on the `sigma_k` ellipse of `cov_ne`.
pub fn ellipse_samples(s: &VantageSpec) -> Vec<V2> {
    let [a, b, c] = s.cov_ne;
    let tr = a + c;
    let disc = ((a - c) * (a - c) / 4.0 + b * b).sqrt();
    let (l1, l2) = ((tr / 2.0 + disc).max(0.0), (tr / 2.0 - disc).max(0.0));
    let th = 0.5 * geo::atan2(2.0 * b, a - c);
    let (r1, r2) = (s.sigma_k * l1.sqrt(), s.sigma_k * l2.sqrt());
    let (st, ct) = th.sin_cos();
    let mut out = Vec::with_capacity(9 + s.hypotheses_ne.len());
    out.push(s.predicted_ne);
    for k in 0..8 {
        let (sp, cp) = (k as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
        let (u, v) = (r1 * cp, r2 * sp);
        out.push([
            s.predicted_ne[0] + u * ct - v * st,
            s.predicted_ne[1] + u * st + v * ct,
        ]);
    }
    out
}

/// Fraction of `samples` in line of sight from `from`.
pub fn coverage(grid: &Grid, from: V2, samples: &[V2]) -> f32 {
    let seen = samples
        .iter()
        .filter(|p| grid.line_of_sight(from, **p))
        .count();
    seen as f32 / samples.len().max(1) as f32
}

/// `p`, or the nearest point within `max_m` of it with `margin` clearance
/// (the corridor constraint: a prediction inside an obstacle is moved to the
/// free space next to it). `p` itself when none is found.
pub fn snap_free(grid: &Grid, p: V2, margin: f32, max_m: f32) -> V2 {
    if grid.clearance(p).unwrap_or(f32::INFINITY) >= margin {
        return p;
    }
    let mut best = (p, f32::INFINITY);
    let n = (max_m / CELL_M).ceil() as i32;
    for i in -n..=n {
        for j in -n..=n {
            let q = [p[0] + i as f32 * CELL_M, p[1] + j as f32 * CELL_M];
            let d = geo::dist(p, q);
            if d <= max_m && d < best.1 && grid.clearance(q).unwrap_or(f32::INFINITY) >= margin {
                best = (q, d);
            }
        }
    }
    best.0
}

/// The first obstacle on `from → to` and its width along its surface.
pub fn occluder_between(grid: &Grid, from: V2, to: V2) -> Option<Occluder> {
    let d = geo::dist(from, to);
    if d < 1e-3 {
        return None;
    }
    let dir = geo::scale(geo::sub(to, from), 1.0 / d);
    let hit = grid.march(from, dir, d - 0.3)?;
    let ne = geo::add(from, geo::scale(dir, hit));
    // Width: the longest occupied run through the hit, 0.1 m steps each
    // side, over directions 22.5° apart, from a little behind the hit's
    // front face (or the hit itself when that is already past a thin wall).
    // A wall seen at a slant is as wide as it is long, not as thin as its
    // run across the line of sight.
    let occupied = |p: V2| grid.clearance(p).is_some_and(|c| c < 0.15);
    let behind = geo::add(ne, geo::scale(dir, 0.15));
    let base = if occupied(behind) { behind } else { ne };
    let run = |u: V2| {
        (1..=60)
            .take_while(|k| occupied(geo::add(base, geo::scale(u, *k as f32 * 0.1))))
            .count() as f32
            * 0.1
    };
    let width_m = (0..8)
        .map(|k| {
            let (s, c) = (k as f32 * std::f32::consts::FRAC_PI_8).sin_cos();
            run([c, s]) + run([-c, -s]) + 0.1
        })
        .fold(0.0f32, f32::max);
    Some(Occluder { ne, width_m })
}

/// The centre of the candidate ring: the prediction, or, when it lies off
/// the obstacle grid, the point toward it that the grid still covers.
fn ring_centre(grid: &Grid, from: V2, pred: V2, standoff: f32) -> V2 {
    if grid.cell(pred).is_some() {
        return pred;
    }
    let d = geo::dist(from, pred);
    let inside = (GRID_N as f32 * CELL_M / 2.0 - 1.0 - standoff).max(1.0);
    geo::add(from, geo::scale(geo::sub(pred, from), inside.min(d) / d))
}

/// Choose the vantage point for `s` from the vehicle at `from`. A point
/// further than `fence.1` from `fence.0` (home and the geofence radius) is
/// refused like one outside the search bound.
pub fn choose(
    grid: &Grid,
    s: &VantageSpec,
    from: V2,
    fence: Option<(V2, f32)>,
    margin: f32,
    max_speed: f32,
) -> VantageChoice {
    let pred = snap_free(grid, s.predicted_ne, SNAP_MARGIN_M, SNAP_MAX_M);
    let mut snapped = s.clone();
    snapped.predicted_ne = pred;
    let mut samples = ellipse_samples(&snapped);
    samples.extend(
        s.hypotheses_ne
            .iter()
            .map(|h| snap_free(grid, *h, SNAP_MARGIN_M, SNAP_MAX_M)),
    );
    let occluder = occluder_between(grid, from, pred);
    let here = coverage(grid, from, &samples);
    if here > 0.99 {
        return VantageChoice {
            point: Some(from),
            coverage: here,
            occluder,
            path: vec![from],
        };
    }
    let v = max_speed.max(0.5);
    let centre = ring_centre(grid, from, pred, s.standoff_m);
    // Every free ring point in the bound that sees more than the vehicle
    // sees now, with a lower bound on its cost (the straight line). A bound
    // that is not a number refuses every point.
    let mut cands: Vec<(f32, V2, f32)> = Vec::new();
    for dr in [0.0f32, 2.0, -2.0] {
        let r = (s.standoff_m + dr).max(2.0);
        let mut deg = 0.0f32;
        while deg < 360.0 {
            let p = geo::add(centre, geo::scale(geo::bearing_unit(deg.to_radians()), r));
            deg += RING_STEP_DEG;
            let in_bound = geo::dist(p, s.anchor_ne) <= s.max_radius_m;
            let in_fence = fence.is_none_or(|(home, r)| geo::dist(p, home) <= r);
            if !(in_bound && in_fence) {
                continue;
            }
            match grid.clearance(p) {
                Some(c) if c >= margin => {}
                _ => continue,
            }
            let cov = coverage(grid, p, &samples);
            if cov <= here {
                continue;
            }
            let lb = geo::dist(from, p) / v + COVERAGE_WEIGHT_S * (1.0 - cov);
            cands.push((lb, p, cov));
        }
    }
    cands.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best: Option<(f32, V2, f32, Vec<V2>)> = None;
    // One flood from the vehicle routes to every candidate; a path is
    // rebuilt only while a candidate could still beat the best found.
    if let Some(flood) = (!cands.is_empty())
        .then(|| planner::flood(grid, from, margin))
        .flatten()
    {
        for (lb, p, cov) in cands {
            if best.as_ref().is_some_and(|b| lb >= b.0) {
                break;
            }
            let Some(path) = flood.path(grid, p) else {
                continue;
            };
            let len: f32 = path.windows(2).map(|w| geo::dist(w[0], w[1])).sum();
            let cost = len / v + COVERAGE_WEIGHT_S * (1.0 - cov);
            if best.as_ref().is_none_or(|b| cost < b.0) {
                best = Some((cost, p, cov, path));
            }
        }
    }
    match best {
        Some((_, p, cov, path)) => VantageChoice {
            point: Some(p),
            coverage: cov,
            occluder,
            path,
        },
        // Nowhere reachable sees more: the vehicle stays where it sees part
        // of the area.
        None if here > 0.0 => VantageChoice {
            point: Some(from),
            coverage: here,
            occluder,
            path: vec![from],
        },
        None => VantageChoice {
            point: None,
            coverage: 0.0,
            occluder,
            path: Vec::new(),
        },
    }
}

/// The way from `from` to the point `c` chose. A straight, free way is clear
/// flight, flown and drawn straight; only a way round something is avoiding.
/// With no point nothing blocks the vehicle: no point sees the area.
pub fn plan(grid: &Grid, from: V2, c: &VantageChoice, margin: f32) -> planner::Plan {
    let Some(p) = c.point else {
        return planner::Plan::hold(AvoidState::Clear);
    };
    if planner::segment_clear(grid, from, p, margin) {
        return planner::Plan {
            state: AvoidState::Clear,
            target: Some(p),
            goal: Some(p),
            path: vec![from, p],
            min_clearance: grid.clearance(p).filter(|c| c.is_finite()),
        };
    }
    let minc = c
        .path
        .iter()
        .filter_map(|q| grid.clearance(*q))
        .fold(f32::INFINITY, f32::min);
    planner::Plan {
        state: AvoidState::Detour,
        target: Some(planner::along(&c.path, planner::LOOKAHEAD_M)),
        goal: Some(p),
        path: planner::decimate(&c.path, 16),
        min_clearance: minc.is_finite().then_some(minc),
    }
}

#[cfg(test)]
mod tests;
