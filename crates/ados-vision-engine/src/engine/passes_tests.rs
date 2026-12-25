//! What the trackers keep across a mix of whole-frame and crop batches, boxes
//! below the published threshold, and a detector that fails.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex as StdMutex;

use ados_protocol::framebus::{BoundingBox, DetectionHead, LockState, ModelKind, TrackState};

use super::*;

const W: u32 = 640;
const H: u32 = 360;
const INPUT: u32 = 320;
const SUBJECT: [f32; 4] = [450.0, 150.0, 24.0, 60.0];

fn person([x, y, width, height]: [f32; 4], confidence: f32) -> Detection {
    Detection {
        bbox: Some(BoundingBox {
            x,
            y,
            width,
            height,
        }),
        class_label: "person".into(),
        confidence,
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

/// What the detector sees: the whole frame's people, and whether it answers.
#[derive(Default)]
struct Scene {
    people: StdMutex<Vec<Detection>>,
    down: AtomicBool,
}

impl Scene {
    fn show(&self, people: Vec<Detection>) {
        *self.people.lock().unwrap() = people;
    }
}

/// Reports the scene on the whole frame, and on a crop the subject alone,
/// standing in its middle as the crop is cut round it.
struct Detector(Arc<Scene>);

impl LoadedModel for Detector {
    fn infer(&self, _: &[u8], w: u32, h: u32, _: FrameFormat) -> Result<Vec<Detection>> {
        if self.0.down.load(Ordering::SeqCst) {
            return Err(anyhow!("timed out"));
        }
        if (w, h) == (W, H) {
            return Ok(self.0.people.lock().unwrap().clone());
        }
        let (bw, bh) = (51.2, 128.0);
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        Ok(vec![person([cx - bw / 2.0, cy - bh / 2.0, bw, bh], 0.9)])
    }
}

struct SceneBackend(Arc<Scene>);

impl VisionBackend for SceneBackend {
    fn load(&self, _: &ModelMetadata) -> Result<Box<dyn LoadedModel>> {
        Ok(Box::new(Detector(self.0.clone())))
    }
    fn name(&self) -> &str {
        "scene"
    }
    fn is_inference_capable(&self) -> bool {
        true
    }
}

async fn engine() -> (Arc<VisionEngine>, Arc<Scene>) {
    let scene = Arc::new(Scene::default());
    let e = VisionEngine::with_tracker(
        Box::new(SceneBackend(scene.clone())),
        4,
        true,
        TrackerConfig::default(),
    );
    e.register_model(ModelMetadata {
        id: "det".into(),
        kind: ModelKind::Detection,
        execution: ModelExecution::EngineRun,
        input_width: INPUT,
        input_height: INPUT,
        input_format: FrameFormat::Rgb24,
        output_classes: vec!["person".into()],
        model_path: Some("/scene".into()),
        head: DetectionHead::Yolo8,
    })
    .await
    .unwrap();
    e.configure_crop_primary("det", None, 500_000_000);
    (e, scene)
}

/// Batch `k` of a 10 Hz detector.
async fn batch(e: &VisionEngine, k: u64) -> Result<DetectionBatch> {
    let desc = FrameDescriptor {
        v: ados_protocol::framebus::FRAMEBUS_DESCRIPTOR_VERSION,
        camera_id: "main".into(),
        frame_id: k,
        ts_ns: 1_000_000_000 + k * 100_000_000,
        ts_sensor_ns: None,
        exposure_ns: None,
        trigger_seq: None,
        timebase: ados_protocol::framebus::TIMEBASE_HOST,
        width: W,
        height: H,
        format: FrameFormat::Rgb24,
        seq: k,
        slot: 0,
        shm_name: String::new(),
        byte_len: W * H * 3,
        hfov_deg: None,
        mount_pitch_deg: None,
    };
    let frame = vec![90u8; (W * H * 3) as usize];
    e.infer_and_publish("det", &desc, &frame).await
}

#[tokio::test]
async fn a_bystander_gains_and_keeps_an_id_while_the_crop_follows_the_subject() {
    let (e, scene) = engine().await;
    let bystander = |k: u64| person([40.0 + 5.0 * k as f32, 150.0, 24.0, 60.0], 0.9);
    scene.show(vec![person(SUBJECT, 0.9), bystander(0)]);
    let first = batch(&e, 0).await.unwrap();
    let subject = e.designate("main", &first.detections[0]).await.unwrap();

    let (mut crops, mut seen) = (0, Vec::new());
    for k in 1..46 {
        scene.show(vec![person(SUBJECT, 0.9), bystander(k)]);
        let b = batch(&e, k).await.unwrap();
        assert!(
            b.detections
                .iter()
                .any(|d| d.track_id == Some(subject) && d.lock_state == Some(LockState::Locked)),
            "batch {k}: {b:?}"
        );
        if b.crop_window.is_some() {
            crops += 1;
            continue;
        }
        let other = b
            .detections
            .iter()
            .find(|d| d.bbox.unwrap().x < 400.0)
            .expect("the whole frame shows the bystander");
        seen.push((other.track_id, other.track_state));
    }
    assert!(crops > 30, "{crops} crop batches");
    let id = seen[1].0.expect("an id on the third whole frame");
    assert_ne!(id, subject);
    assert!(
        seen[1..]
            .iter()
            .all(|&s| s == (Some(id), Some(TrackState::Confirmed))),
        "{seen:?}"
    );
}

#[tokio::test]
async fn a_box_below_the_published_threshold_keeps_its_track_and_is_not_published() {
    let (e, scene) = engine().await;
    let show = |c| scene.show(vec![person(SUBJECT, c)]);
    show(0.9);
    let mut id = None;
    for k in 0..3 {
        id = batch(&e, k).await.unwrap().detections[0].track_id;
    }
    assert!(id.is_some());
    // Partly hidden for longer than a track lives unseen.
    show(0.15);
    for k in 3..33 {
        let b = batch(&e, k).await.unwrap();
        assert!(
            b.detections
                .iter()
                .all(|d| (d.confidence - 0.15).abs() > 1e-3),
            "{b:?}"
        );
    }
    show(0.9);
    let back = batch(&e, 33).await.unwrap();
    assert_eq!(back.detections[0].track_id, id);
}

#[tokio::test]
async fn a_detector_that_fails_publishes_the_lock_coasting_then_lost() {
    let (e, scene) = engine().await;
    scene.show(vec![person(SUBJECT, 0.9)]);
    let first = batch(&e, 0).await.unwrap();
    let id = e.designate("main", &first.detections[0]).await.unwrap();
    batch(&e, 1).await.unwrap();

    let mut rx = e.subscribe_detections();
    scene.down.store(true, Ordering::SeqCst);
    let mut states = Vec::new();
    for k in 2..102 {
        assert!(batch(&e, k).await.is_err());
        let Ok(b) = rx.try_recv() else { continue };
        // Nowhere was looked at, so an overlay keeps nothing as seen.
        let w = b.crop_window.expect("an empty window");
        assert_eq!((w.width, w.height), (0.0, 0.0));
        states.extend(
            b.detections
                .iter()
                .filter(|d| d.track_id == Some(id))
                .map(|d| d.lock_state.unwrap()),
        );
    }
    states.dedup();
    assert_eq!(states, [LockState::Uncertain, LockState::Lost]);
    // With nobody left to report, a dead detector is silent.
    assert!(batch(&e, 102).await.is_err());
    assert!(rx.try_recv().is_err());
}
