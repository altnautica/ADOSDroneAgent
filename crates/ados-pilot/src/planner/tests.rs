use super::*;
use crate::obstacles::Obstacles;
use ados_protocol::pilot::Candidates;

fn follow_goal(n: f32, e: f32, subject: V2, radius: f32, angle_deg: f32) -> Goal {
    let mut g = Goal::new(GoalKind::Follow, [n, e, -4.0], 5.0);
    g.subject_ne = Some(subject);
    g.candidates = Some(Candidates {
        ring_center_ne: subject,
        radius_m: radius,
        angle_deg,
        angle_span_deg: 90.0,
    });
    g
}

fn obs_with(points: &[V2], center: V2) -> Obstacles {
    let mut o = Obstacles::new();
    o.grid_mut().reset(center);
    for p in points {
        o.grid_mut().mark(*p);
    }
    o.grid_mut().transform();
    o
}

#[test]
fn clear_goal_is_kept() {
    let o = obs_with(&[], [0.0, 0.0]);
    let p = plan(
        &o.grid,
        &follow_goal(5.0, 0.0, [10.0, 0.0], 5.0, 180.0),
        [0.0, 0.0],
        1.5,
    );
    assert_eq!(p.state, AvoidState::Clear);
    assert_eq!(p.target, Some([5.0, 0.0]));
}

#[test]
fn trunk_on_the_goal_gives_a_detour() {
    // A 0.5 m trunk sits on the follow goal 5 m behind the subject.
    let mut trunk = Vec::new();
    for di in -2..=2 {
        for dj in -2..=2 {
            trunk.push([5.0 + di as f32 * 0.1, dj as f32 * 0.1]);
        }
    }
    let o = obs_with(&trunk, [0.0, 0.0]);
    let p = plan(
        &o.grid,
        &follow_goal(5.0, 0.0, [10.0, 0.0], 5.0, 180.0),
        [0.0, 0.0],
        1.5,
    );
    assert_eq!(p.state, AvoidState::Detour);
    let g = p.goal.unwrap();
    assert!(clearance(&o.grid, g) >= 1.5);
    assert!(geo::dist(p.target.unwrap(), [0.0, 0.0]) <= LOOKAHEAD_M + 0.3);
    assert!(p.path.len() <= 16);
}

#[test]
fn wall_around_every_candidate_blocks() {
    // A full ring wall at 2 m around the vehicle: nothing reachable.
    let mut wall = Vec::new();
    for k in 0..360 {
        let b = (k as f32).to_radians();
        wall.push([2.0 * b.cos(), 2.0 * b.sin()]);
    }
    let o = obs_with(&wall, [0.0, 0.0]);
    let p = plan(
        &o.grid,
        &follow_goal(6.0, 0.0, [11.0, 0.0], 5.0, 180.0),
        [0.0, 0.0],
        0.8,
    );
    assert_eq!(p.state, AvoidState::Blocked);
    assert_eq!(p.target, None);
}

#[test]
fn candidate_without_line_of_sight_is_rejected() {
    // A long east-west wall between the vehicle side and the subject, with the
    // goal on the wall: every candidate behind the wall sees the subject, but
    // the ones south of it (vehicle side) do not.
    let mut wall = Vec::new();
    for k in -60..=60 {
        wall.push([7.5, k as f32 * 0.1]);
    }
    let o = obs_with(&wall, [0.0, 0.0]);
    let goal = follow_goal(7.5, 0.0, [10.0, 0.0], 2.5, 180.0);
    let p = plan(&o.grid, &goal, [0.0, 0.0], 1.0);
    if let Some(g) = p.goal {
        assert!(
            o.line_of_sight(g, [10.0, 0.0]),
            "chosen candidate {g:?} cannot see the subject"
        );
    }
}

#[test]
fn a_subject_beyond_the_grid_is_followed_around_what_blocks_the_way() {
    // The subject 26 m north and the follow goal 6 m short of it, both off
    // the 32 m grid, with a 6 m row of trunks across the way 5 m ahead: the
    // vehicle routes around the row toward the goal instead of holding.
    let row: Vec<V2> = (-30..=30).map(|k| [5.0, k as f32 * 0.1]).collect();
    let o = obs_with(&row, [0.0, 0.0]);
    let goal = follow_goal(20.0, 0.0, [26.0, 0.0], 6.0, 180.0);
    let p = plan(&o.grid, &goal, [0.0, 0.0], 1.5);
    assert_eq!(p.state, AvoidState::Detour, "{p:?}");
    let cand = p.goal.unwrap();
    assert!(o.grid.cell(cand).is_none(), "aims at {cand:?} on the grid");
    assert_eq!(p.path.last(), Some(&cand));
    // Every route point past the start keeps the margin, and the way out of
    // the grid is nearer the candidate than the vehicle is.
    let route = &p.path[1..p.path.len() - 1];
    assert!(
        route.iter().all(|q| clearance(&o.grid, *q) >= 1.5),
        "{route:?}"
    );
    let exit = route.last().unwrap();
    assert!(
        geo::dist(*exit, cand) < geo::dist([0.0, 0.0], cand) - 10.0,
        "{exit:?}"
    );
    assert!(geo::dist(p.target.unwrap(), [0.0, 0.0]) <= LOOKAHEAD_M + 0.3);
    // Walled in on every side, the same goal still holds.
    let ring: Vec<V2> = (0..360)
        .map(|k| geo::scale(geo::bearing_unit((k as f32).to_radians()), 2.0))
        .collect();
    let o = obs_with(&ring, [0.0, 0.0]);
    let p = plan(&o.grid, &goal, [0.0, 0.0], 0.8);
    assert_eq!(p.state, AvoidState::Blocked);
    assert_eq!(p.target, None);
}

/// The goal 7 m north, its subject 3 m further, a wall 5 m north between
/// them and the vehicle, from `west` to `east`.
fn behind_a_wall(west: i32, east: i32) -> (Obstacles, Goal) {
    let wall: Vec<V2> = (west * 5..=east * 5)
        .map(|k| [5.0, k as f32 * 0.2])
        .collect();
    let goal = follow_goal(7.0, 0.0, [10.0, 0.0], 3.0, 180.0);
    (obs_with(&wall, [0.0, 0.0]), goal)
}

#[test]
fn a_detour_across_most_of_the_grid_is_found() {
    let (o, goal) = behind_a_wall(-14, 14);
    let p = plan(&o.grid, &goal, [0.0, 0.0], 1.0);
    assert_eq!(p.state, AvoidState::Detour, "{p:?}");
    let out = p.path.iter().map(|q| q[1].abs()).fold(0.0, f32::max);
    assert!(out > 14.0, "round the wall's end: {:?}", p.path);
}

#[test]
fn a_detour_outside_the_fence_is_none() {
    // The wall runs off the grid to the west: its east end is the only way.
    let (o, goal) = behind_a_wall(-16, 2);
    let from = [0.0, 0.0];
    let at = |fence| {
        let motion = Motion {
            speed_mps: 1.0,
            now_ms: 0,
        };
        let bounds = Bounds {
            subject: None,
            fence,
        };
        plan_committed(
            &o.grid,
            &goal,
            from,
            1.0,
            motion,
            &mut Commit::default(),
            bounds,
        )
    };
    assert_eq!(at(None).state, AvoidState::Detour);
    // The fence leaves the goal in and the wall's east end out.
    let fence = Fence::new([5.0, -6.0], 8.8, from);
    assert!(!fence.outside([7.0, 0.0], 0.0) && fence.outside([5.0, 3.1], CELL_M));
    let p = at(Some(fence));
    assert_eq!(p.state, AvoidState::Blocked, "{p:?}");
}

#[test]
fn along_walks_the_polyline() {
    let p = along(&[[0.0, 0.0], [1.0, 0.0], [1.0, 3.0]], 2.0);
    assert!((p[0] - 1.0).abs() < 1e-5 && (p[1] - 1.0).abs() < 1e-5);
}
