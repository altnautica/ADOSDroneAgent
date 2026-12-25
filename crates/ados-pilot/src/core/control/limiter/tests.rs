//! Properties of the joint solve over seeded random people, posts and asks.

use super::solve::{solve, worst, Line};
use super::{brake_limit, stop_cap, Braked, V2};
use crate::core::control::BrakeGeom;
use crate::core::limit;
use crate::geo;
use crate::obstacles::Obstacles;

const R: f32 = 3.0;
const A: f32 = 2.5;
const G: BrakeGeom = BrakeGeom {
    margin: 1.5,
    body_m: 0.4,
};
/// Cases per property.
const CASES: u64 = 300;

/// A small deterministic generator, one stream per case.
struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.unit()
    }

    fn vec(&mut self, most: f32) -> V2 {
        let r = self.range(0.0, most);
        geo::scale(geo::bearing_unit(self.range(0.0, std::f32::consts::TAU)), r)
    }
}

fn rng(case: u64) -> Rng {
    let mut r = Rng(case.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5DEE_CE66);
    r.unit();
    r
}

/// The half-plane of a standing person at `at`, kept 3.4 m off.
fn person(at: V2) -> Line {
    let d = geo::norm(at).max(1e-3);
    let cap = if d > 3.4 {
        stop_cap(d, 0.0, A, 3.4)
    } else {
        d - 3.4
    };
    Line {
        u: geo::scale(at, 1.0 / d),
        cap,
        by: limit::PERSON,
    }
}

fn people(r: &mut Rng, n: usize) -> Vec<Line> {
    (0..n)
        .map(|_| {
            let d = r.range(0.5, 6.0);
            person(geo::scale(
                geo::bearing_unit(r.range(0.0, std::f32::consts::TAU)),
                d,
            ))
        })
        .collect()
}

/// `n` thin posts 1.2-5 m off.
fn posts(r: &mut Rng, n: usize) -> Obstacles {
    let mut o = Obstacles::new();
    o.grid_mut().reset([0.0, 0.0]);
    for _ in 0..n {
        let d = r.range(1.2, 5.0);
        o.grid_mut().mark(geo::scale(
            geo::bearing_unit(r.range(0.0, std::f32::consts::TAU)),
            d,
        ));
    }
    o.grid_mut().transform();
    o
}

fn free(v: V2) -> Braked {
    Braked {
        v,
        cut: false,
        close: false,
        by: 0,
    }
}

fn brake(o: &Obstacles) -> impl Fn(V2) -> Braked + '_ {
    move |v| brake_limit(o, [0.0, 0.0], [0.0, 0.0], v, A, G, 0)
}

/// The least worst violation of any velocity the brake lets through, by
/// trying them.
fn best_of_all(lines: &[Line], brake: impl Fn(V2) -> Braked) -> f32 {
    let mut best = worst(lines, geo::clamp_len(brake([0.0; 2]).v, R));
    for k in 0..72 {
        let e = geo::bearing_unit((k as f32 * 5.0).to_radians());
        for s in 1..=15 {
            let v = geo::scale(e, R * s as f32 / 15.0);
            let w = worst(lines, v);
            if w < best && !brake(v).cut {
                best = w;
            }
        }
    }
    best
}

#[test]
fn the_order_of_people_changes_nothing() {
    for case in 0..CASES {
        let mut r = rng(case);
        let n = 2 + (case % 5) as usize;
        let mut p = people(&mut r, n);
        let o = posts(&mut r, (case % 4) as usize);
        let ask = r.vec(R);
        let first = solve(ask, &p, None, R, brake(&o));
        for _ in 0..n {
            p.rotate_left(1);
            assert_eq!(solve(ask, &p, None, R, brake(&o)), first, "case {case}");
        }
        p.reverse();
        assert_eq!(solve(ask, &p, None, R, brake(&o)), first, "case {case}");
    }
}

#[test]
fn free_space_behind_always_gives_a_back_away() {
    for case in 0..CASES {
        let mut r = rng(case);
        let bearing = r.range(0.0, std::f32::consts::TAU);
        let d = r.range(0.3, 3.3);
        let p = person(geo::scale(geo::bearing_unit(bearing), d));
        let ask = r.vec(R);
        let v = solve(ask, &[p], None, R, free).v;
        let away = -geo::dot(p.u, v);
        let need = (-p.cap).min(R);
        assert!(
            away >= need - 1e-2,
            "case {case}: {d:.2} m off, away {away}"
        );
        // A closer person never weakens the escape.
        let nearer = person(geo::scale(geo::bearing_unit(bearing), d * 0.8));
        let w = solve([0.0; 2], &[nearer], None, R, free).v;
        let need = (3.4 - d * 0.8).min(R);
        assert!(-geo::dot(p.u, w) >= need - 1e-2, "case {case}");
    }
}

#[test]
fn a_limited_velocity_is_finite_and_inside_every_cap() {
    let fence = Line {
        u: [1.0, 0.0],
        cap: 0.4,
        by: limit::GEOFENCE,
    };
    for case in 0..CASES {
        let mut r = rng(case);
        let p = people(&mut r, (case % 4) as usize);
        let o = posts(&mut r, (case % 5) as usize);
        let ask = r.vec(R);
        let v = solve(ask, &p, Some(fence), R, brake(&o)).v;
        assert!(v.iter().all(|x| x.is_finite()), "case {case}: {v:?}");
        assert!(geo::norm(v) <= R + 1e-3, "case {case}: {v:?}");
        // No stop along it ends inside a post's margin it is outside of now,
        // and no post inside the margin is flown at.
        for q in o.points_near([0.0; 2], 6.0, 0) {
            let d = geo::norm(q);
            let toward = geo::dot(v, q) / d;
            if d < G.margin + 0.2 {
                assert!(toward <= 0.5 + 1e-3, "case {case}: {v:?} at {q:?}");
                continue;
            }
            let s = geo::norm(v);
            let stop = s * 0.8 + s * s / (2.0 * A);
            let along = toward / s.max(1e-3) * d;
            let near = along.clamp(0.0, stop);
            let miss = geo::dist(q, geo::scale(v, near / s.max(1e-3)));
            assert!(
                miss >= G.margin - 0.05,
                "case {case}: {v:?} stops {miss:.2} m from {q:?}"
            );
        }
    }
}

#[test]
fn adding_a_person_never_leaves_the_worst_violation_above_the_least_possible() {
    let mut gaps = Vec::new();
    for case in 0..CASES / 5 {
        let mut r = rng(case);
        let mut p = people(&mut r, 1);
        let o = posts(&mut r, (case % 4) as usize);
        let ask = r.vec(R);
        for _ in 0..3 {
            p.extend(people(&mut r, 1));
            let v = solve(ask, &p, None, R, brake(&o)).v;
            let gap = worst(&p, v) - best_of_all(&p, brake(&o));
            gaps.push((gap, case, p.len()));
        }
    }
    gaps.sort_by(|a, b| b.0.total_cmp(&a.0));
    eprintln!("past the best tried: {:.3?}", &gaps[..8]);
    assert!(gaps[0].0 <= 0.05, "past the best tried: {:.3?}", gaps[0]);
}

/// Between two people in open space the vehicle leaves the nearer one until
/// both are violated alike, never flying at either.
#[test]
fn between_two_people_the_nearer_one_is_left_first() {
    let (a, b) = (person([1.0, 0.0]), person([-2.0, 0.0]));
    let v = solve([0.0; 2], &[a, b], None, R, free).v;
    // 2.4 m/s short of one, 1.4 of the other: 0.5 m/s evens them out.
    assert!((v[0] + 0.5).abs() < 0.02, "{v:?}");
    let v = solve(
        [0.0; 2],
        &[person([1.5, 0.0]), person([-1.5, 0.0])],
        None,
        R,
        free,
    )
    .v;
    assert!(v[0].abs() < 0.02, "{v:?}");
}

/// The fence gives way to a person, and only to a person.
#[test]
fn the_fence_holds_unless_a_person_needs_the_room() {
    let fence = Line {
        u: [-1.0, 0.0],
        cap: 0.0,
        by: limit::GEOFENCE,
    };
    let out = solve([-2.0, 1.0], &[], Some(fence), R, free);
    assert!(
        out.v[0].abs() < 1e-3 && (out.v[1] - 1.0).abs() < 1e-3,
        "{out:?}"
    );
    assert_eq!(out.by, limit::GEOFENCE);
    let v = solve([0.0; 2], &[person([1.4, 0.0])], Some(fence), R, free).v;
    assert!((v[0] + 2.0).abs() < 0.02, "backs out past the fence: {v:?}");
}
