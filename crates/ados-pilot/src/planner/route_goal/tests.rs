use super::*;
use crate::obstacles::CELL_M;

/// How far the planar scan of these flights sees, m.
const SEES_M: f32 = 12.0;

fn grid_of(at: V2, points: &[V2]) -> Grid {
    let mut grid = Grid::default();
    grid.reset(at);
    for p in points {
        grid.mark(*p);
    }
    grid.transform();
    grid
}

/// Points every quarter metre from `a` to `b`.
fn line(a: V2, b: V2) -> Vec<V2> {
    let n = (geo::dist(a, b) / CELL_M).ceil() as usize;
    (0..=n)
        .map(|k| geo::add(a, geo::scale(geo::sub(b, a), k as f32 / n as f32)))
        .collect()
}

/// The box of half-size 3 m round `[9, 0]`.
fn closed_box() -> Vec<V2> {
    let c = [[6.0, -3.0], [12.0, -3.0], [12.0, 3.0], [6.0, 3.0]];
    (0..4).flat_map(|k| line(c[k], c[(k + 1) % 4])).collect()
}

fn ask(grid: &Grid, from: V2, goal: V2, need_m: f32, now_ms: u64) -> RouteAsk<'_> {
    RouteAsk {
        grid,
        from,
        down: -5.0,
        goal,
        need_m,
        fence: None,
        now_ms,
    }
}

/// Seen free in a scan from `at`: within its range, nothing nearer on the
/// way.
fn seen(grid: &Grid, at: V2, p: V2) -> bool {
    let d = geo::dist(at, p);
    d < CELL_M
        || (d <= SEES_M
            && grid
                .march(at, geo::scale(geo::sub(p, at), 1.0 / d), d)
                .is_none())
}

struct Flight {
    trail: Vec<V2>,
    reached: bool,
    /// Turns back along the wall before it was passed.
    turns: u32,
}

/// Fly the held route 2 m at a time from the origin to `goal` past `walls`,
/// each seen only on the grid round the vehicle.
fn fly(walls: &[V2], goal: V2) -> Flight {
    let mut r = Router::new();
    let mut pos = [0.0, 0.0];
    let mut f = Flight {
        trail: vec![pos],
        reached: false,
        turns: 0,
    };
    let mut way = 0.0f32;
    for k in 0..200u64 {
        let grid = grid_of(pos, walls);
        r.observe(&grid, &grid, pos, -5.0, 500 * k, |p| seen(&grid, pos, p));
        r.local_goal(&ask(&grid, pos, goal, 1.5, 500 * k))
            .unwrap_or_else(|e| panic!("{e} at {pos:?}"));
        let next = along_from(&r.held.as_ref().unwrap().0.path, pos, 2.0);
        let east = next[1] - pos[1];
        if east.abs() > 0.5 {
            if way * east < 0.0 && next[0] < 10.0 {
                f.turns += 1;
            }
            way = east;
        }
        pos = next;
        f.trail.push(pos);
        if geo::dist(pos, goal) < 1.0 {
            f.reached = true;
            break;
        }
    }
    f
}

#[test]
fn walls_wider_than_the_grid_are_rounded_without_turning_back() {
    for width in [40.0, 60.0, 100.0] {
        // Across the way 10 m north, its middle a little off the straight
        // way, the goal 10 m behind it.
        let half = width / 2.0;
        let wall = line([10.0, 1.0 - half], [10.0, 1.0 + half]);
        let f = fly(&wall, [20.0, 0.0]);
        assert!(f.reached, "{width} m: ended at {:?}", f.trail.last());
        assert_eq!(f.turns, 0, "{width} m: {:?}", f.trail);
        let len: f32 = f.trail.windows(2).map(|w| geo::dist(w[0], w[1])).sum();
        assert!(len < 1.5 * width + 30.0, "{width} m: flew {len} m");
        let hit = f
            .trail
            .iter()
            .any(|p| wall.iter().any(|w| geo::dist(*p, *w) < 0.6));
        assert!(!hit, "{width} m: {:?}", f.trail);
    }
}

#[test]
fn a_dead_end_deeper_than_the_grid_is_left_the_way_in() {
    // A U open to the south, its arms reaching past the grid.
    let mut walls = line([10.0, -8.0], [10.0, 8.0]);
    walls.extend(line([-22.0, -8.0], [10.0, -8.0]));
    walls.extend(line([-22.0, 8.0], [10.0, 8.0]));
    let f = fly(&walls, [25.0, 0.0]);
    assert!(f.reached, "ended at {:?}", f.trail.last());
    let len: f32 = f.trail.windows(2).map(|w| geo::dist(w[0], w[1])).sum();
    assert!(len < 160.0, "flew {len} m: {:?}", f.trail);
}

#[test]
fn a_wall_across_the_way_is_routed_round_and_an_enclosed_goal_is_not() {
    let grid = grid_of([0.0, 0.0], &line([6.0, -10.0], [6.0, 10.0]));
    let p = Router::new()
        .local_goal(&ask(&grid, [0.0, 0.0], [40.0, 0.0], 1.5, 0))
        .unwrap();
    assert!(
        p[1].abs() > 8.0,
        "the route goes round the wall's end: {p:?}"
    );
    let grid = grid_of([0.0, 0.0], &closed_box());
    assert_eq!(
        Router::new().local_goal(&ask(&grid, [0.0, 0.0], [9.0, 0.0], 0.5, 0)),
        Err(PlanError::NoPath)
    );
}

#[test]
fn a_goal_just_behind_a_wall_is_reached_though_its_tile_is_too_tight() {
    // The wall reads at 6.375 m; the goal keeps 1.6 m from it, the centre of
    // the tile it lies in (7.5 m) does not.
    let grid = grid_of([0.0, 0.0], &line([6.3, -5.0], [6.3, 5.0]));
    let goal = [7.975, 0.1];
    assert!(grid.clearance(goal).unwrap() >= 1.5);
    assert!(grid.clearance([7.5, 0.5]).unwrap() < 1.5);
    let mut r = Router::new();
    r.local_goal(&ask(&grid, [0.0, 0.0], goal, 1.5, 0)).unwrap();
    let path = &r.held.as_ref().unwrap().0.path;
    assert_eq!(path.last(), Some(&goal));
    let round = path.iter().map(|p| p[1].abs()).fold(0.0, f32::max);
    assert!(round > 5.0, "round the wall, not through it: {path:?}");
    // Nearer the wall than the clearance kept, it stays out of reach.
    let tight = [7.4, 0.1];
    assert_eq!(
        Router::new().local_goal(&ask(&grid, [0.0, 0.0], tight, 1.5, 0)),
        Err(PlanError::NoPath)
    );
}

#[test]
fn a_search_that_found_no_route_stands_for_its_time() {
    let shut = grid_of([0.0, 0.0], &closed_box());
    let open = grid_of([0.0, 0.0], &[]);
    let goal = [9.0, 0.0];
    let mut r = Router::new();
    let at = |g, goal, t| ask(g, [0.0, 0.0], goal, 0.5, t);
    assert!(r.local_goal(&at(&shut, goal, 1000)).is_err());
    let last = 1000 + NO_ROUTE_MS - 1;
    assert_eq!(
        r.local_goal(&at(&open, goal, last)),
        Err(PlanError::NoPath),
        "not searched again yet"
    );
    assert!(r.local_goal(&at(&open, goal, last + 1)).is_ok());
    // Another goal is searched for at once.
    assert!(r.local_goal(&at(&shut, goal, 9000)).is_err());
    assert!(r.local_goal(&at(&shut, [0.0, 12.0], 9001)).is_ok());
}

#[test]
fn a_search_out_of_budget_keeps_the_route_while_nothing_blocks_it() {
    let open = grid_of([0.0, 0.0], &[]);
    let goal = [40.0, 0.0];
    let mut r = Router::new();
    let p = r.local_goal(&ask(&open, [0.0, 0.0], goal, 1.5, 0)).unwrap();
    r.router = GlobalRouter::new(RouteConfig {
        max_scan: 1,
        ..RouteConfig::default()
    });
    // Old, but open: flown on.
    for t in [20_000, 20_100] {
        let again = r.local_goal(&ask(&open, [0.0, 0.0], goal, 1.5, t));
        assert_eq!(again, Ok(p));
    }
    // Blocked: nothing is left to fly, and nothing is proven.
    let wall = grid_of([0.0, 0.0], &line([6.0, -10.0], [6.0, 10.0]));
    assert_eq!(
        r.local_goal(&ask(&wall, [0.0, 0.0], goal, 1.5, 30_000)),
        Err(PlanError::Timeout)
    );
}

#[test]
fn the_way_round_outside_the_fence_is_shut() {
    // A wall from 4 m west to far east: the way round its west end.
    let grid = grid_of([0.0, 0.0], &line([6.0, -4.0], [6.0, 15.9]));
    let route = |home: V2, dist: f32| {
        let a = RouteAsk {
            fence: Some(Fence::new(home, dist, [0.0, 0.0])),
            ..ask(&grid, [0.0, 0.0], [14.0, 0.0], 1.5, 0)
        };
        let mut r = Router::new();
        r.local_goal(&a)
            .map(|_| r.held.as_ref().unwrap().0.path.clone())
    };
    let west = |p: &[V2]| p.iter().all(|q| q[1] < 2.0);
    assert!(west(&route([0.0, 0.0], 100.0).unwrap()));
    // The fence cuts the west end off (home east of the way): round the east.
    let path = route([10.0, 27.0], 30.0).unwrap();
    assert!(path.iter().any(|q| q[1] > 15.0), "{path:?}");
    // And both ends: no route.
    assert_eq!(route([7.0, 5.5], 10.0), Err(PlanError::NoPath));
}

#[test]
fn a_wall_left_behind_is_remembered_until_seen_open_at_its_height() {
    let wall = line([6.0, -3.0], [6.0, 3.0]);
    let (at, away) = ([0.0, 0.0], [0.0, 40.0]);
    let mut m = TileMemory::default();
    let near = grid_of(at, &wall);
    let far = grid_of(away, &wall);
    let shut = |m: &TileMemory, down: f32, t: u64| {
        let tiles = Tiles {
            down,
            now_ms: t,
            ..Tiles::new(&far, Some(m), away, 1.5)
        };
        tiles.landing([6.1, 0.1]) != [6.1, 0.1]
    };
    assert!(!shut(&m, -5.0, 0), "unknown");
    m.observe(&near, &near, at, -5.0, 0, |p| seen(&near, at, p));
    assert!(shut(&m, -5.0, 1000));
    assert!(!shut(&m, -10.0, 1000), "nothing known at another height");
    // Clear on the grid, but hidden: still believed there. A walker over it
    // changes nothing either.
    let gone = grid_of(at, &[]);
    m.observe(&gone, &gone, at, -5.0, 2000, |_| false);
    m.observe(&near, &gone, at, -5.0, 2000, |_| true);
    assert!(shut(&m, -5.0, 2000));
    // The estimate steps: the wall keeps its place against the vehicle.
    m.shift([0.0, 0.0, 3.0]);
    assert!(shut(&m, -2.0, 2000) && !shut(&m, -5.0, 2000));
    m.shift([0.0, 0.0, -3.0]);
    m.observe(&gone, &gone, at, -5.0, 3000, |_| true);
    assert!(!shut(&m, -5.0, 3000));
}

#[test]
fn a_route_proof_finds_the_way_round_a_wall_and_proves_an_enclosed_goal() {
    let grid = grid_of([0.0, 0.0], &line([6.0, -10.0], [6.0, 10.0]));
    let mut r = Router::new();
    // A goal against the wall's far side is still joined.
    assert_eq!(
        r.connects(&grid, [0.0, 0.0], [7.0, 0.0], 1.0, 0),
        Some(true)
    );
    // Beyond the reach nothing is proven.
    assert_eq!(r.connects(&grid, [0.0, 0.0], [250.0, 0.0], 1.0, 0), None);
    let grid = grid_of([0.0, 0.0], &closed_box());
    assert_eq!(
        r.connects(&grid, [0.0, 0.0], [9.0, 0.0], 1.0, 0),
        Some(false)
    );
    // The held route is untouched by a proof.
    assert!(r.held.is_none());
}

#[test]
fn the_local_goal_runs_on_from_the_nearest_point_of_the_route() {
    let path = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];
    let p = along_from(&path, [4.0, 1.0], 8.0);
    assert!(geo::dist(p, [10.0, 2.0]) < 1e-3, "{p:?}");
}
