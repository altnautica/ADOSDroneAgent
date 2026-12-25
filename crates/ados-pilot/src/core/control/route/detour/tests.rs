use serde_json::json;

use super::*;
use crate::config::Settings;
use crate::core::control::route::{RouteFeed, RouteItem};
use crate::obstacles::{BoxPlace, Level};

/// A pilot at the origin whose scan returns `range_m` across a metre
/// straight north (a person's width at 10 m, or a post's).
fn seeing(range_m: f32, walker: bool) -> Pilot {
    let mut p = Pilot::new(Settings::default());
    p.obstacles.movers.flight.margin = p.margin();
    if walker {
        let batch = json!({"v": 4, "model_id": "person", "camera_id": "front", "detections": [
            {"class_label": "person", "confidence": 0.9, "track_id": 7,
             "track_state": "confirmed", "world_pos": [0.0, range_m, 0.0]}]});
        p.obstacles
            .movers
            .ingest_detections(&batch, Err(BoxPlace::NoPose), 1000);
    }
    let ranges: Vec<f32> = (0..360)
        .map(|i| {
            if !(3..=357).contains(&i) {
                range_m
            } else {
                0.0
            }
        })
        .collect();
    let scan = json!({"angle_start_rad": 0.0,
        "angle_increment_rad": std::f32::consts::TAU / 360.0, "ranges_m": ranges});
    let level = Level {
        roll: 0.0,
        pitch: 0.0,
        yaw: 0.0,
        agl: None,
    };
    p.obstacles.ingest_scan(&scan, level, [0.0, 0.0], 3.0, 1000);
    p.obstacles.rebuild([0.0, 0.0], 1000);
    p
}

#[test]
fn a_walker_on_a_waypoint_never_proves_it_unreachable() {
    let wp = [10.0, 0.0, -5.0];
    let mut p = seeing(10.0, true);
    // The planners' grid holds the walker and their way on ...
    assert_eq!(p.obstacles.grid.clearance([10.0, 0.0]), Some(0.0));
    // ... but the waypoint is free again once they walk on.
    assert_eq!(p.unreachable([0.0, 0.0], wp, -5.0, 1000), Proof::None);
    // The same returns from something that stands prove it.
    let mut p = seeing(10.0, false);
    assert_eq!(
        p.unreachable([0.0, 0.0], wp, -5.0, 1000),
        Proof::Never(GAP_INSIDE)
    );
}

#[test]
fn a_new_flight_or_mission_has_its_detours_again() {
    let used = Tries {
        seq: Some(5),
        detours: MAX_DETOURS,
        ..Tries::default()
    };
    let mut p = Pilot::new(Settings::default());
    p.fc.armed = true;
    p.route.tries = used;
    p.detour_tick(1000);
    assert_eq!(p.route.tries.detours, MAX_DETOURS, "the same flight");
    p.fc.armed = false;
    p.detour_tick(2000);
    assert_eq!(p.route.tries.detours, 0, "landed");
    let item = |n: f32| RouteItem {
        seq: 5,
        cmd: 16,
        ned: Some([n, 0.0, -5.0]),
        here: false,
        up_m: None,
    };
    let feed = |n: f32| RouteFeed {
        items: vec![item(n)],
        ..RouteFeed::default()
    };
    p.route.set_feed(feed(10.0));
    p.route.tries = used;
    p.route.set_feed(feed(10.0));
    assert_eq!(p.route.tries.detours, MAX_DETOURS, "the same mission");
    p.route.set_feed(feed(20.0));
    assert_eq!(p.route.tries.detours, 0, "another mission");
}

#[test]
fn a_proof_under_way_proves_nothing_until_its_answer_is_there() {
    let held = crate::core::tests::planning::Held::default();
    let wp = [0.0, 10.0, -5.0];
    let mut p = seeing(10.0, false);
    p.plan_on(Box::new(held.clone()));
    for now in [1000, 1020, 1040] {
        assert_eq!(p.unreachable([0.0, 0.0], wp, -5.0, now), Proof::Asked);
    }
    assert_eq!(held.waiting(), 1, "asked once");
    held.answer();
    p.take_plans(1060);
    assert!(p.proof_ready(1060));
    // A way is there: the waypoint is not proven unreachable.
    assert_eq!(p.unreachable([0.0, 0.0], wp, -5.0, 1060), Proof::None);
    assert!(!p.proof_ready(1060), "an answer is read once");
    // An answer nobody read in time is asked for again.
    assert_eq!(p.unreachable([0.0, 0.0], wp, -5.0, 1080), Proof::Asked);
    held.answer();
    p.take_plans(1100);
    assert_eq!(p.unreachable([0.0, 0.0], wp, -5.0, 3000), Proof::Asked);
}
