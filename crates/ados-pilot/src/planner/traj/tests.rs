use super::*;
use crate::obstacles::Obstacles;

#[test]
fn the_look_moves_to_a_plan_turned_down_in_another_direction() {
    let deg = |d: f32| d.to_radians();
    // None held: the plan's bearing.
    assert_eq!(next_look(None, deg(30.0)), deg(30.0));
    // A bearing inside the view of the one held keeps it.
    assert_eq!(next_look(Some(deg(30.0)), deg(60.0)), deg(30.0));
    assert_eq!(next_look(Some(deg(170.0)), deg(-170.0)), deg(170.0));
    // One beyond the view's half-angle replaces it: the vehicle turned
    // to the first and a new obstacle sent the next plan elsewhere.
    assert_eq!(next_look(Some(deg(30.0)), deg(-60.0)), deg(-60.0));
    assert_eq!(next_look(Some(deg(0.0)), deg(180.0)), deg(180.0));
}

#[test]
fn the_look_lasts_its_hold_and_clears_with_the_goal() {
    let mut p = Flown::default();
    assert_eq!(p.look(0), None);
    p.look = Some((1.0, 2_000 + LOOK_HOLD_MS));
    assert_eq!(p.look(2_000), Some(1.0));
    assert_eq!(p.look(2_000 + LOOK_HOLD_MS - 1), Some(1.0));
    assert_eq!(p.look(2_000 + LOOK_HOLD_MS), None);
    p.clear();
    assert_eq!(p.look(2_000), None);
}

/// A planar scan from the origin, `range(bearing)` metres (0: nothing).
fn scan(o: &mut Obstacles, range: impl Fn(f32) -> f32, now_ms: u64) {
    let ranges: Vec<f32> = (0..360).map(|i| range((i as f32).to_radians())).collect();
    let payload = serde_json::json!({"angle_start_rad": 0.0,
        "angle_increment_rad": std::f32::consts::TAU / 360.0, "ranges_m": ranges});
    let level = crate::obstacles::Level {
        roll: 0.0,
        pitch: 0.0,
        yaw: 0.0,
        agl: None,
    };
    o.ingest_scan(&payload, level, [0.0, 0.0], 3.0, now_ms);
    o.rebuild([0.0, 0.0], now_ms);
}

fn scene(o: &Obstacles, now_ms: u64) -> Scene {
    Scene::of(o, None, now_ms)
}

fn once(o: &Obstacles, g: &TrajGoal) -> Outcome {
    TrajPlanner::new().replan(&scene(o, g.now_ms), g, &mut Flown::default())
}

fn from_rest(goal: V2, now_ms: u64) -> TrajGoal {
    TrajGoal {
        pos: [0.0, 0.0],
        body: [0.0, 0.0],
        down: -5.0,
        start: [[0.0, 0.0]; 3],
        goal,
        goal_vel: [0.0, 0.0],
        margin: 1.0,
        heading: None,
        subject: None,
        fence: None,
        limits: Limits {
            v_max: 3.0,
            a_max: 2.5,
            j_max: 10.0,
        },
        now_ms,
    }
}

#[test]
fn a_route_search_out_of_budget_keeps_the_plan_and_a_proof_drops_it() {
    for (budget, out) in [
        (1, Outcome::Kept(PlanError::Timeout)),
        (8_000_000, Outcome::Blocked),
    ] {
        let mut p = TrajPlanner::new();
        p.router = Router::with_budget(budget);
        let mut o = Obstacles::new();
        scan(&mut o, |_| 0.0, 1000);
        let near = from_rest([5.0, 0.0], 1000);
        let mut f = Flown::default();
        assert_eq!(
            p.replan(&scene(&o, 1000), &near, &mut f),
            Outcome::Committed
        );
        // A closed room well past the plan; the next goal is outside it.
        scan(&mut o, |_| 10.0, 1100);
        let far = from_rest([40.0, 0.0], 1100);
        assert_eq!(p.replan(&scene(&o, 1100), &far, &mut f), out);
        let kept = out != Outcome::Blocked;
        assert_eq!(f.committed.plan().is_some(), kept, "{out:?}");
    }
}

#[test]
fn a_way_round_outside_the_fence_is_no_way() {
    // A 12 m wall 5 m north, the goal 3 m behind it.
    let wall = |b: f32| match b.cos() > 0.1 && (5.0 * b.tan()).abs() <= 6.0 {
        true => 5.0 / b.cos(),
        false => 0.0,
    };
    let mut o = Obstacles::new();
    scan(&mut o, wall, 1000);
    let at = |dist: Option<f32>| TrajGoal {
        fence: dist.map(|d| Fence::new([0.0, 0.0], d, [0.0, 0.0])),
        ..from_rest([8.0, 0.0], 1000)
    };
    let open = once(&o, &at(None));
    assert_ne!(open, Outcome::Blocked, "round the wall's end");
    let fenced = once(&o, &at(Some(8.0)));
    assert_eq!(fenced, Outcome::Blocked);
}
