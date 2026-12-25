//! What a designation locks onto, when it is refused, and when a plugin's
//! carries the operator's on.

use ados_protocol::framebus::{BoundingBox, LockState};

use super::*;
use crate::backend::MockBackend;

fn person(x: f32) -> Detection {
    Detection {
        bbox: Some(BoundingBox {
            x,
            y: 100.0,
            width: 40.0,
            height: 100.0,
        }),
        class_label: "person".into(),
        confidence: 0.9,
        track_id: None,
        assoc_confidence: None,
        lock_state: None,
        attributes: None,
        mask: None,
        keypoints: None,
        depth: None,
        world_pos: None,
        track_state: None,
        appearance_id: None,
    }
}

fn request(target: Detection) -> DesignateTrack {
    DesignateTrack {
        camera_id: "cam".into(),
        target,
        track_id: None,
        continues: false,
        motion_lease: false,
    }
}

/// A plugin asking to continue the operator's designation.
fn again(motion_lease: bool) -> DesignateTrack {
    DesignateTrack {
        continues: true,
        motion_lease,
        ..request(person(100.0))
    }
}

fn engine(tracker: bool) -> Arc<VisionEngine> {
    VisionEngine::with_tracker(Box::new(MockBackend), 4, tracker, TrackerConfig::default())
}

/// An engine whose clock the test sets, in ms.
fn clocked() -> (Arc<VisionEngine>, impl FnMut(u64)) {
    let e = engine(true);
    let feed = ados_time::SimFeed::new();
    e.set_clock(ados_time::Clock::Sim(feed.clone()));
    let mut seq = 0;
    let set = move |ms: u64| {
        seq += 1;
        let ns = ms * 1_000_000;
        let tick = ados_time::wire::Tick {
            flags: 0,
            seq,
            sim_ns: ns,
            grant_ns: ns,
            speed: 1.0,
        };
        feed.ingest(&tick, std::time::Instant::now());
    };
    (e, set)
}

async fn step(e: &VisionEngine, dets: Vec<Detection>) -> Vec<Detection> {
    e.apply_tracker("cam", dets, &[], 0, 0, FrameFormat::Rgb24)
        .await
}

async fn origin(e: &VisionEngine) -> DesignationOrigin {
    let trackers = e.trackers.lock().await;
    trackers["cam"].designation().unwrap().origin
}

#[tokio::test]
async fn a_designation_is_refused_while_the_tracker_is_off() {
    let e = engine(false);
    for origin in [DesignationOrigin::Operator, DesignationOrigin::Plugin] {
        assert_eq!(
            e.designate_as(&request(person(100.0)), origin).await,
            Err(DesignateRefusal::TrackerOff)
        );
    }
    assert_eq!(DesignateRefusal::TrackerOff.to_string(), "tracker_off");
    assert!(!e.detection_wanted("cam", e.now_ms()), "nothing is leased");
}

#[tokio::test]
async fn a_named_track_is_locked_wherever_it_moved_to() {
    let e = engine(true);
    let mut out = Vec::new();
    for _ in 0..3 {
        out = step(&e, vec![person(100.0), person(400.0)]).await;
    }
    let far = out[1].track_id.unwrap();
    // The box the operator tapped is stale: the other person stands there now.
    let pick = |id| DesignateTrack {
        track_id: Some(id),
        ..request(person(100.0))
    };
    let id = e
        .designate_as(&pick(far), DesignationOrigin::Operator)
        .await
        .unwrap()
        .track_id;
    let out = step(&e, vec![person(100.0), person(400.0)]).await;
    assert_eq!(out[1].track_id, id);
    assert_eq!(out[1].lock_state, Some(LockState::Locked));
    assert_eq!(out[0].lock_state, None);
}

#[tokio::test]
async fn a_track_no_longer_in_view_is_gone_and_leaves_the_lock_alone() {
    let e = engine(true);
    let mut out = Vec::new();
    for _ in 0..3 {
        out = step(&e, vec![person(100.0), person(400.0)]).await;
    }
    let left = out[1].track_id.unwrap();
    let held = e.designate("cam", &person(100.0)).await;
    step(&e, vec![person(100.0)]).await;
    for id in [left, 999] {
        let req = DesignateTrack {
            track_id: Some(id),
            ..request(person(400.0))
        };
        assert_eq!(
            e.designate_as(&req, DesignationOrigin::Operator).await,
            Err(DesignateRefusal::TrackGone)
        );
    }
    assert_eq!(e.current_track("cam").await, held);
}

#[tokio::test]
async fn a_lease_holder_continues_the_operators_designation_through_a_loss() {
    let (e, mut set) = clocked();
    set(100_000);
    e.designate("cam", &person(100.0)).await.unwrap();
    // Each re-find within the limit carries it on again.
    for at in [129_900, 159_800] {
        set(at);
        let taken = e
            .designate_as(&again(true), DesignationOrigin::Plugin)
            .await
            .unwrap();
        assert!(taken.continued, "at {at}");
        assert_eq!(origin(&e).await, DesignationOrigin::Operator);
    }
    // A measured lock restarts the count of the loss.
    set(180_000);
    step(&e, vec![person(100.0)]).await;
    set(209_000);
    assert!(
        e.designate_as(&again(true), DesignationOrigin::Plugin)
            .await
            .unwrap()
            .continued
    );
    // Lost for longer: a new subject of the plugin's own.
    set(239_000);
    let taken = e
        .designate_as(&again(true), DesignationOrigin::Plugin)
        .await
        .unwrap();
    assert!(!taken.continued && taken.track_id.is_some());
    assert_eq!(origin(&e).await, DesignationOrigin::Plugin);
}

#[tokio::test]
async fn only_the_operators_own_designation_under_a_lease_continues() {
    let plugin = DesignationOrigin::Plugin;
    // Without the motion lease the designation is the plugin's, and it then
    // has no operator's designation left to continue.
    let e = engine(true);
    e.designate("cam", &person(100.0)).await.unwrap();
    for lease in [false, true] {
        let taken = e.designate_as(&again(lease), plugin).await.unwrap();
        assert!(!taken.continued);
        assert_eq!(origin(&e).await, plugin);
    }
    // Nor does a camera nobody designated on.
    let e = engine(true);
    assert!(
        !e.designate_as(&again(true), plugin)
            .await
            .unwrap()
            .continued
    );
    // A plugin that asks for nothing takes its own.
    e.designate("cam", &person(100.0)).await.unwrap();
    let plain = DesignateTrack {
        motion_lease: true,
        ..request(person(100.0))
    };
    assert!(!e.designate_as(&plain, plugin).await.unwrap().continued);
    assert_eq!(origin(&e).await, plugin);
}
