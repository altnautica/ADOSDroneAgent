//! The joint solve: the one velocity that keeps clear of every person at
//! once. Cutting for each person in turn lets the last one win and flies the
//! vehicle at the others; here all of them are weighed together, inside what
//! the obstacle brake and the speed cap leave.
//!
//! A person (or the geofence) is a half-plane `u·v ≤ cap`, `u` the way to
//! them. Inside the distance kept from them the cap is negative: standing
//! still is then too fast, and only backing away satisfies it. When no
//! velocity satisfies everyone, the one whose worst violation is least is
//! flown, then the least past the fence, then the nearest to the ask.

use super::super::Braked;
use crate::geo::{self, V2};

/// A half-plane is met within this, m/s.
const TOL: f32 = 1e-4;
/// Violations this close count as equal, m/s: the nearer to the ask wins.
const TIE_MPS: f32 = 1e-2;
/// Halvings of a relaxation searched for the least one.
const HALVINGS: usize = 22;
/// The most restrictive half-planes the exact solve counts; every one is
/// still counted when an answer is scored.
const LINES_MAX: usize = 12;
/// ... and that candidates are drawn from when obstacles are in the way.
const LINES_DRAWN: usize = 4;
/// Ways all round (5° apart, the brake's own sectors) ...
const WAYS: usize = 72;
/// ... of which at most this many are put to the brake.
const WAYS_BRAKED: usize = 32;

/// One half-plane `u·v ≤ cap`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::core::control) struct Line {
    pub u: V2,
    pub cap: f32,
    /// The [`crate::core::limit`] bit it reports when it acts.
    pub by: u16,
}

impl Line {
    /// How far `v` is past it, m/s (0 when it keeps it).
    pub fn past(&self, v: V2) -> f32 {
        (geo::dot(self.u, v) - self.cap).max(0.0)
    }
}

/// The worst violation of any of `lines` by `v`, m/s.
pub(in crate::core::control) fn worst(lines: &[Line], v: V2) -> f32 {
    lines.iter().map(|l| l.past(v)).fold(0.0, f32::max)
}

/// The people (most restrictive first, whatever order they came in) and the
/// fence, each relaxed by its own amount, inside the speed disk `r`.
struct Region<'a> {
    people: &'a [Line],
    fence: Option<Line>,
    r: f32,
}

impl Region<'_> {
    /// The velocity nearest to `ask` inside the region with the people
    /// relaxed by `tp` and the fence by `tf`, `None` when nothing is: the
    /// ask, its projection on a boundary, or a corner of two.
    fn nearest(&self, ask: V2, tp: f32, tf: f32) -> Option<V2> {
        let mut lines = [(ask, 0.0f32); LINES_MAX + 1];
        let mut n = 0;
        for l in self.people {
            lines[n] = (l.u, l.cap + tp);
            n += 1;
        }
        if let Some(f) = self.fence {
            lines[n] = (f.u, f.cap + tf);
            n += 1;
        }
        let lines = &lines[..n];
        let inside = |v: V2| {
            geo::norm(v) <= self.r + TOL && lines.iter().all(|&(u, c)| geo::dot(u, v) <= c + TOL)
        };
        let start = geo::clamp_len(ask, self.r);
        if inside(start) {
            return Some(start);
        }
        let mut best: Option<(V2, f32)> = None;
        let mut offer = |v: V2| {
            let d = geo::dist(v, ask);
            if best.is_none_or(|b| d < b.1) && inside(v) {
                best = Some((v, d));
            }
        };
        for (i, &(u, c)) in lines.iter().enumerate() {
            offer(geo::add(ask, geo::scale(u, c - geo::dot(u, ask))));
            // Where the line leaves the speed disk.
            let half = self.r * self.r - c * c;
            if half >= 0.0 {
                let (foot, side) = (geo::scale(u, c), [-u[1], u[0]]);
                let half = half.sqrt();
                offer(geo::add(foot, geo::scale(side, half)));
                offer(geo::add(foot, geo::scale(side, -half)));
            }
            for &(w, k) in &lines[i + 1..] {
                let det = u[0] * w[1] - u[1] * w[0];
                if det.abs() > 1e-6 {
                    offer([(c * w[1] - k * u[1]) / det, (u[0] * k - w[0] * c) / det]);
                }
            }
        }
        best.map(|b| b.0)
    }
}

/// The least `t` in 0..=`hi` that `fits`, which every larger one does too.
pub(super) fn least(hi: f32, fits: impl Fn(f32) -> bool) -> f32 {
    if fits(0.0) {
        return 0.0;
    }
    let (mut lo, mut hi) = (0.0, hi);
    for _ in 0..HALVINGS {
        let mid = 0.5 * (lo + hi);
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// The best velocity with no obstacle in the way.
fn open_space(ask: V2, r: &Region) -> V2 {
    // Standing still fits once the people are relaxed by what it violates.
    let still = worst(r.people, [0.0; 2]);
    let far = 2.0 * r.r + r.fence.map_or(0.0, |f| f.cap.abs()) + 1.0;
    let tp = least(still, |t| r.nearest(ask, t, far).is_some());
    let tf = least(far, |t| r.nearest(ask, tp, t).is_some());
    r.nearest(ask, tp, tf).unwrap_or([0.0; 2])
}

/// The slowest speed along `e`, within `r`, at which the worst violation of
/// `lines` is least: that violation is convex in the speed.
fn best_speed(lines: &[Line], e: V2, r: f32) -> f32 {
    let at = |s: f32| worst(lines, geo::scale(e, s));
    let (mut lo, mut hi) = (0.0, r);
    for _ in 0..HALVINGS {
        let (a, b) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
        if at(a) <= at(b) {
            hi = b;
        } else {
            lo = a;
        }
    }
    let top = 0.5 * (lo + hi);
    let low = at(top);
    least(top, |s| at(s) <= low + 1e-3)
}

/// What the solve answers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Solved {
    pub v: V2,
    /// The obstacle brake's verdict on the ask itself.
    pub asked: Braked,
    /// The terms that set the answer ([`crate::core::limit`] bits).
    pub by: u16,
}

/// The velocity to fly for `ask`, within the speed `r`: what `brake` (the
/// obstacle and seen-space limits, which always leave something it accepts)
/// makes of the ask when that keeps every person and the fence, else the
/// best of what it makes of the joint answer in open space. When an obstacle
/// lies in that way too, the ways round it are tried as well: standing
/// still, the push out of a margin, straight away from each person, along
/// each person's boundary, their corners, and all round.
pub(super) fn solve(
    ask: V2,
    people: &[Line],
    fence: Option<Line>,
    r: f32,
    brake: impl Fn(V2) -> Braked,
) -> Solved {
    let fly = |v: V2| {
        let b = brake(v);
        (geo::clamp_len(b.v, r), b.by)
    };
    let past_fence = |v: V2| fence.map_or(0.0, |f| f.past(v));
    let asked = brake(ask);
    let first = if asked.cut || asked.close {
        geo::clamp_len(asked.v, r)
    } else {
        // Untouched, or a push too slow to count as a cut.
        asked.v
    };
    if worst(people, first) <= TOL && past_fence(first) <= TOL {
        return Solved {
            v: first,
            asked,
            by: asked.by,
        };
    }
    // A cap over every speed flown binds nothing. Sorted, so the order the
    // people came in changes nothing.
    let mut lines: Vec<Line> = people.iter().copied().filter(|l| l.cap < r).collect();
    lines.sort_by(|a, b| {
        a.cap
            .total_cmp(&b.cap)
            .then(a.u[0].total_cmp(&b.u[0]))
            .then(a.u[1].total_cmp(&b.u[1]))
    });
    lines.truncate(LINES_MAX);
    let region = Region {
        people: &lines,
        fence,
        r,
    };
    let acted = people
        .iter()
        .chain(&fence)
        .filter(|l| l.past(ask) > TOL)
        .fold(asked.by, |by, l| by | l.by);
    let open = open_space(ask, &region);
    let (v, by) = fly(open);
    let near = |v: V2| {
        worst(people, v) <= worst(people, open) + TIE_MPS
            && past_fence(v) <= past_fence(open) + TIE_MPS
    };
    if near(v) {
        return Solved {
            v,
            asked,
            by: acted | by,
        };
    }
    let drawn = &lines[..lines.len().min(LINES_DRAWN)];
    let mut tries = vec![(v, by), fly([0.0; 2]), (first, asked.by)];
    for (i, l) in drawn.iter().enumerate() {
        tries.push(fly(geo::scale(l.u, -r)));
        let on = geo::add(ask, geo::scale(l.u, l.cap - geo::dot(l.u, ask)));
        tries.push(fly(geo::clamp_len(on, r)));
        for m in &drawn[i + 1..] {
            let det = l.u[0] * m.u[1] - l.u[1] * m.u[0];
            if det.abs() > 1e-6 {
                let corner = [
                    (l.cap * m.u[1] - m.cap * l.u[1]) / det,
                    (l.u[0] * m.cap - m.u[0] * l.cap) / det,
                ];
                tries.push(fly(geo::clamp_len(corner, r)));
            }
        }
    }
    // All round, the ways that would leave everyone clearest first, until
    // none left can beat what is found. Where the brake turns a way aside,
    // going straight on as fast as it leaves is tried too.
    let mut ways: Vec<(f32, V2)> = (0..WAYS)
        .map(|k| {
            let e = geo::bearing_unit(std::f32::consts::TAU * k as f32 / WAYS as f32);
            let v = geo::scale(e, best_speed(&lines, e, r));
            (worst(people, v), v)
        })
        .filter(|w| geo::norm(w.1) > TOL)
        .collect();
    ways.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut least_past = tries
        .iter()
        .map(|t| worst(people, t.0))
        .fold(f32::INFINITY, f32::min);
    for &(bound, v) in ways.iter().take(WAYS_BRAKED) {
        if bound >= least_past {
            break;
        }
        let e = geo::scale(v, 1.0 / geo::norm(v));
        let turned = fly(v);
        let straight = fly(geo::scale(e, geo::dot(turned.0, e).max(0.0)));
        for t in [turned, straight] {
            least_past = least_past.min(worst(people, t.0));
            tries.push(t);
        }
    }
    tries.retain(|t| worst(people, t.0) <= least_past + TIE_MPS);
    let least_out = tries
        .iter()
        .map(|t| past_fence(t.0))
        .fold(f32::INFINITY, f32::min);
    tries.retain(|t| past_fence(t.0) <= least_out + TIE_MPS);
    let best = tries
        .into_iter()
        .min_by(|a, b| geo::dist(a.0, ask).total_cmp(&geo::dist(b.0, ask)));
    let (v, by) = best.unwrap_or(([0.0; 2], 0));
    Solved {
        v,
        asked,
        by: acted | by,
    }
}
