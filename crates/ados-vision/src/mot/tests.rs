use ados_protocol::framebus::TrackState;

use super::scene_tests::{person, run, score, Scene, Walker};
use super::*;

fn ids_of(
    ids: &[Vec<Option<u32>>],
    frames: &[super::scene_tests::Frame],
    walker: usize,
) -> Vec<u32> {
    let mut out: Vec<u32> = frames
        .iter()
        .zip(ids)
        .flat_map(|(f, fi)| {
            f.truth
                .iter()
                .zip(fi)
                .filter(move |(gt, _)| **gt == walker)
                .filter_map(|(_, id)| *id)
        })
        .collect();
    out.dedup();
    out
}

#[test]
fn a_track_is_born_after_three_hits_with_a_monotonic_id() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    for k in 0..2 {
        mot.update(
            &[person(100.0 + k as f32, 100.0, 40.0, 100.0, 0.9)],
            &[],
            None,
        );
        let out = mot.output(0).unwrap();
        assert_eq!((out.track_id, out.state), (None, TrackState::Tentative));
    }
    mot.update(&[person(102.0, 100.0, 40.0, 100.0, 0.9)], &[], None);
    assert_eq!(mot.output(0).unwrap().track_id, Some(1));
    // A one-frame blob never gets an id, and the next real track gets id 2.
    mot.update(
        &[
            person(103.0, 100.0, 40.0, 100.0, 0.9),
            person(600.0, 100.0, 40.0, 100.0, 0.9),
        ],
        &[],
        None,
    );
    assert_eq!(mot.output(1).unwrap().track_id, None);
    for _ in 0..3 {
        mot.update(&[person(500.0, 300.0, 40.0, 100.0, 0.9)], &[], None);
    }
    assert_eq!(mot.output(0).unwrap().track_id, Some(2));
    assert_eq!(
        mot.tracks().count(),
        2,
        "the first track is still held, lost"
    );
}

#[test]
fn a_lost_track_is_removed_after_max_age() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    let ms = |k: u64| Some(k * 100_000_000);
    for k in 0..3 {
        mot.update(&[person(100.0, 100.0, 40.0, 100.0, 0.9)], &[], ms(k));
    }
    // Last seen at 0.2 s: lost from 0.3 s, still held at 1.7 s (1.5 s unseen).
    for k in 3..18 {
        mot.update(&[], &[], ms(k));
        assert_eq!(
            mot.tracks().next().map(|t| t.state),
            Some(TrackState::Lost),
            "k={k}"
        );
    }
    mot.update(&[], &[], ms(18));
    assert_eq!(mot.tracks().count(), 0);
}

#[test]
fn two_crossing_walkers_keep_their_ids_through_a_half_second_occlusion() {
    // The near walker (larger, lower) passes in front of the far one, which
    // the detector misses for 0.5 s around the crossing.
    let near = Walker::new(400.0, 400.0, 80.0, 60.0, 150.0);
    let mut far = Walker::new(720.0, 380.0, -80.0, 44.0, 110.0);
    far.hidden.push((1.75, 2.25));
    let scene = Scene {
        jitter_px: 1.0,
        ..Scene::new(vec![near, far])
    };
    let frames = scene.frames(4.0, 7);
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    let ids = run(&mut mot, &frames, false);
    let (a, b) = (ids_of(&ids, &frames, 0), ids_of(&ids, &frames, 1));
    assert_eq!(a.len(), 1, "near walker ids {a:?}");
    assert_eq!(b.len(), 1, "far walker ids {b:?}");
    assert_ne!(a, b);
    assert_eq!(score(&frames, &ids).id_switches, 0);
}

#[test]
fn a_partly_hidden_walker_keeps_its_track_on_low_score_boxes() {
    let mut w = Walker::new(300.0, 400.0, 60.0, 50.0, 130.0);
    w.partial.push((1.0, 2.0));
    let frames = Scene::new(vec![w]).frames(3.0, 1);
    let partial: Vec<usize> = (0..frames.len())
        .filter(|&k| frames[k].dets.first().is_some_and(|d| d.confidence < 0.5))
        .collect();
    assert_eq!(partial.len(), 10);

    let mut mot = MultiObjectTracker::new(MotConfig::default());
    let ids = run(&mut mot, &frames, false);
    let id = ids[5][0].expect("confirmed before the occlusion");
    for &k in &partial {
        assert_eq!(
            ids[k][0],
            Some(id),
            "frame {k} keeps the id on a low score box"
        );
    }
    assert_eq!(ids_of(&ids, &frames, 0), vec![id]);

    // Without the low-score pass the same boxes are dropped and the track
    // goes lost: the second pass is what holds it.
    let cfg = MotConfig {
        low_score: 0.5,
        ..MotConfig::default()
    };
    let mut plain = MultiObjectTracker::new(cfg);
    let ids = run(&mut plain, &frames, false);
    assert!(partial.iter().all(|&k| ids[k][0].is_none()));
}

/// Image shift of a camera panning at 30 deg/s, turning back every second, for
/// a 90 deg lens 1280 px wide (focal length 640 px).
fn pan_30_deg_s(t: f64) -> f32 {
    let rate = 640.0 * 30f64.to_radians();
    let phase = t % 2.0;
    let x = if phase < 1.0 { phase } else { 2.0 - phase };
    (rate * (x - 0.5)) as f32
}

#[test]
fn ego_motion_warp_keeps_ids_through_a_30_deg_s_pan() {
    let walkers = vec![
        Walker::new(600.0, 400.0, 20.0, 50.0, 120.0),
        Walker::new(670.0, 400.0, 20.0, 50.0, 120.0),
    ];
    let scene = Scene {
        dt: 0.2,
        pan: pan_30_deg_s,
        jitter_px: 1.0,
        ..Scene::new(walkers)
    };
    let frames = scene.frames(6.0, 3);
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    let ids = run(&mut mot, &frames, true);
    let m = score(&frames, &ids);
    assert_eq!(m.id_switches, 0, "with the warp: {m:?}");
    assert_eq!(ids_of(&ids, &frames, 0).len(), 1);
    assert_eq!(ids_of(&ids, &frames, 1).len(), 1);

    // The same frames without the warp lose or swap ids at the turn-backs:
    // the scene is hard enough to need it.
    let mut blind = MultiObjectTracker::new(MotConfig::default());
    let ids = run(&mut blind, &frames, false);
    let m = score(&frames, &ids);
    let distinct = ids_of(&ids, &frames, 0).len() + ids_of(&ids, &frames, 1).len();
    assert!(m.id_switches > 0 || distinct > 2, "without the warp: {m:?}");
}

#[test]
fn homography_maps_points_and_rejects_infinity() {
    let h = Homography::translation(5.0, -2.0);
    assert_eq!(h.map(1.0, 1.0), Some((6.0, -1.0)));
    assert_eq!(Homography::IDENTITY.map(3.0, 4.0), Some((3.0, 4.0)));
    let degenerate = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(degenerate.map(1.0, 1.0), None);
}

#[test]
fn classes_never_share_a_track() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    for _ in 0..3 {
        mot.update(&[person(100.0, 100.0, 40.0, 100.0, 0.9)], &[], None);
    }
    let mut car = person(100.0, 100.0, 40.0, 100.0, 0.9);
    car.class_label = "car".into();
    mot.update(&[car], &[], None);
    assert_eq!(mot.output(0).unwrap().state, TrackState::Tentative);
}

#[test]
fn world_positions_are_filtered_per_track() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    for k in 0..10 {
        let mut d = person(100.0, 100.0, 40.0, 100.0, 0.9);
        d.world_pos = Some([k as f64 * 0.1, 2.0, 0.0]);
        mot.update(&[d], &[], None);
    }
    let (pos, vel) = mot.tracks().next().unwrap().world.unwrap();
    assert!((pos[0] - 0.9).abs() < 0.1, "x {}", pos[0]);
    assert!((vel[0] - 1.0).abs() < 0.3, "vx {}", vel[0]);
}

#[test]
fn bind_moves_an_id_onto_another_detection_and_keeps_ids_unique() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    let two = [
        person(100.0, 100.0, 40.0, 100.0, 0.9),
        person(400.0, 100.0, 40.0, 100.0, 0.9),
    ];
    for _ in 0..3 {
        mot.update(&two, &[], None);
    }
    let (a, b) = (
        mot.output(0).unwrap().track_id.unwrap(),
        mot.output(1).unwrap().track_id.unwrap(),
    );
    mot.bind(1, a);
    assert_eq!(mot.output(1).unwrap().track_id, Some(a));
    assert_eq!(mot.output(0).unwrap().track_id, Some(b));
    // A detection no track took gets a confirmed track on demand.
    mot.update(&[person(800.0, 100.0, 40.0, 100.0, 0.3)], &[], None);
    let id = mot.confirm_at(0).unwrap();
    assert!(id > b);
    assert_eq!(mot.output(0).unwrap().state, TrackState::Confirmed);
}

/// A walker and a followed subject, seen by a detector that looks at the whole
/// frame twice a second and only at a window around the subject in between.
fn whole_and_crop(mot: &mut MultiObjectTracker, k: u64) -> Option<TrackOutput> {
    let subject = person(600.0, 200.0, 40.0, 100.0, 0.9);
    // 80 px/s: between two whole frames it leaves its own box.
    let bystander = person(100.0 + 8.0 * k as f32, 200.0, 40.0, 100.0, 0.9);
    let ts = Some(1_000_000_000 + k * 100_000_000);
    if k.is_multiple_of(5) {
        mot.update(&[subject, bystander], &[], ts);
        return mot.output(1);
    }
    let area = SearchArea {
        window: BoundingBox {
            x: 500.0,
            y: 100.0,
            width: 240.0,
            height: 300.0,
        },
        class_label: Some("person"),
    };
    mot.update_in(&[subject], &[], ts, Some(&area));
    None
}

#[test]
fn a_bystander_outside_the_crop_gains_and_keeps_one_id() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    // It walks up to the window, never into it.
    let seen: Vec<_> = (0..45)
        .filter_map(|k| whole_and_crop(&mut mot, k))
        .map(|o| (o.track_id, o.state))
        .collect();
    // Three looks confirm it, however many crops ran in between.
    assert_eq!(seen[1], (None, TrackState::Tentative));
    let id = seen[2].0.expect("an id on the third look");
    assert!(
        seen[2..]
            .iter()
            .all(|&s| s == (Some(id), TrackState::Confirmed)),
        "{seen:?}"
    );
    assert_eq!(mot.tracks().count(), 2);
}

#[test]
fn a_search_misses_only_the_tracks_it_could_have_found() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    let mut car = person(300.0, 100.0, 80.0, 60.0, 0.9);
    car.class_label = "car".into();
    let near = person(100.0, 100.0, 40.0, 100.0, 0.9);
    let far = person(700.0, 100.0, 40.0, 100.0, 0.9);
    for _ in 0..3 {
        mot.update(&[near.clone(), car.clone(), far.clone()], &[], None);
    }
    let area = SearchArea {
        window: BoundingBox {
            x: 50.0,
            y: 50.0,
            width: 400.0,
            height: 200.0,
        },
        class_label: Some("person"),
    };
    mot.update_in(&[], &[], None, Some(&area));
    let states: Vec<_> = mot.tracks().map(|t| (t.id, t.state)).collect();
    assert_eq!(
        states,
        [
            (1, TrackState::Lost),
            (2, TrackState::Confirmed),
            (3, TrackState::Confirmed)
        ]
    );
    // The whole frame looks everywhere: now all three are missed.
    mot.update(&[], &[], None);
    assert!(mot.tracks().all(|t| t.state == TrackState::Lost));
}

#[test]
fn a_weak_box_extends_a_track_and_never_starts_one() {
    let mut mot = MultiObjectTracker::new(MotConfig::default());
    let at = |score| [person(100.0, 100.0, 40.0, 100.0, score)];
    for _ in 0..5 {
        mot.update(&at(0.15), &[], None);
        assert_eq!(mot.output(0), None);
    }
    for _ in 0..3 {
        mot.update(&at(0.9), &[], None);
    }
    for _ in 0..30 {
        mot.update(&at(0.12), &[], None);
        assert_eq!(mot.output(0).unwrap().track_id, Some(1));
    }
}
