//! The detector pass on a crop around the designated track.
//!
//! The replay is a person walking away from a camera at the follow standoff:
//! the subject's box per detector batch, 1280x720, shrinking from 136 px to
//! 81 px tall over about 5 s while the camera's pitch throws it up and down by
//! up to 190 px. The detector is a stand-in with the measured recall cliff of
//! a person detector run on the whole frame: it finds the subject only when
//! the subject is at least `MIN_MODEL_HEIGHT` pixels tall in the model's input
//! (124 px in a 720 px frame squeezed into a 640 px input). It finds the
//! subject in the pixels it is handed, so a crop that magnifies the subject
//! brings it back above the cliff and a crop that cuts it misses it.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use ados_protocol::framebus::{BoundingBox, Detection, DetectionHead, LockState, ModelKind};

const W: u32 = 1280;
const H: u32 = 720;
/// The detector's square input.
const MODEL_IN: u32 = 640;
/// Smallest subject height, in model-input pixels, the stand-in detector finds.
const MIN_MODEL_HEIGHT: f32 = 110.0;
const BACKGROUND: [u8; 3] = [70, 95, 60];
const WALKER: [u8; 3] = [200, 40, 40];

/// The walker's box `[x, y, w, h]` per detector batch, from the frame the
/// subject was designated on.
const WALK_AWAY: [[f32; 4]; 16] = [
    [617.0, 314.0, 67.0, 136.0],
    [620.0, 306.0, 64.0, 130.0],
    [624.0, 295.0, 61.0, 121.0],
    [623.0, 281.0, 58.0, 119.0],
    [618.0, 119.0, 58.0, 120.0],
    [620.0, 227.0, 55.0, 113.0],
    [619.0, 422.0, 54.0, 110.0],
    [623.0, 333.0, 51.0, 105.0],
    [623.0, 238.0, 49.0, 101.0],
    [625.0, 258.0, 47.0, 98.0],
    [627.0, 251.0, 46.0, 91.0],
    [629.0, 246.0, 44.0, 90.0],
    [634.0, 236.0, 43.0, 87.0],
    [638.0, 78.0, 43.0, 94.0],
    [640.0, 116.0, 42.0, 88.0],
    [642.0, 341.0, 40.0, 81.0],
];

fn person(b: BoundingBox, confidence: f32) -> Detection {
    Detection {
        bbox: Some(b),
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

fn bbox([x, y, width, height]: [f32; 4]) -> BoundingBox {
    BoundingBox {
        x,
        y,
        width,
        height,
    }
}

/// The bounding box of the walker-coloured pixels in an rgb24 frame. A
/// resampled crop blends the walker's edge into the background, so the test is
/// a threshold, not an exact colour.
fn walker_in(frame: &[u8], w: u32, h: u32) -> Option<BoundingBox> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for y in 0..h {
        for x in 0..w {
            let o = ((y * w + x) * 3) as usize;
            if frame[o] > 135 && frame[o + 1] < 70 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x0 < x1).then(|| BoundingBox {
        x: x0 as f32,
        y: y0 as f32,
        width: (x1 - x0) as f32,
        height: (y1 - y0) as f32,
    })
}

/// A person detector with a recall cliff: it reports the walker only when the
/// walker, stretched into the model's input like the real preprocessing does,
/// is at least `MIN_MODEL_HEIGHT` tall, and only when the walker is whole in the
/// pixels it is handed (a box cut by the frame edge is not a person). It
/// counts its calls and logs the image size of each.
struct CliffDetector {
    calls: Arc<AtomicUsize>,
    log: Arc<std::sync::Mutex<Vec<(u32, u32)>>>,
}

impl LoadedModel for CliffDetector {
    fn infer(&self, frame: &[u8], w: u32, h: u32, f: FrameFormat) -> Result<Vec<Detection>> {
        assert_eq!(f, FrameFormat::Rgb24);
        assert_eq!(frame.len(), (w * h * 3) as usize);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.log.lock().unwrap().push((w, h));
        let Some(b) = walker_in(frame, w, h) else {
            return Ok(Vec::new());
        };
        let cut =
            b.x <= 0.0 || b.y <= 0.0 || b.x + b.width >= w as f32 || b.y + b.height >= h as f32;
        let model_height = b.height * MODEL_IN as f32 / h as f32;
        if cut || model_height < MIN_MODEL_HEIGHT {
            return Ok(Vec::new());
        }
        Ok(vec![person(b, 0.7)])
    }
}

/// A re-id model that embeds a crop by its mean colour.
struct ColourReid;

impl LoadedModel for ColourReid {
    fn infer(&self, _: &[u8], _: u32, _: u32, _: FrameFormat) -> Result<Vec<Detection>> {
        Ok(Vec::new())
    }
    fn embed(&self, crop: &[u8], _: u32, _: u32, _: FrameFormat) -> Result<Option<Vec<f32>>> {
        let (px, _) = crop.as_chunks::<3>();
        let n = px.len().max(1) as f32;
        let mut sum = [0f32; 3];
        for p in px {
            for c in 0..3 {
                sum[c] += p[c] as f32;
            }
        }
        Ok(Some(sum.iter().map(|s| s / n).collect()))
    }
}

struct CliffBackend {
    calls: Arc<AtomicUsize>,
    log: Arc<std::sync::Mutex<Vec<(u32, u32)>>>,
}

/// A model that loads but fails every run (a crop model exported at an input
/// its config does not state).
struct BrokenDetector;

impl LoadedModel for BrokenDetector {
    fn infer(&self, _: &[u8], _: u32, _: u32, _: FrameFormat) -> Result<Vec<Detection>> {
        Err(anyhow!("input shape mismatch"))
    }
}

impl VisionBackend for CliffBackend {
    fn load(&self, meta: &ModelMetadata) -> Result<Box<dyn LoadedModel>> {
        Ok(match meta.kind {
            ModelKind::Tracking => Box::new(ColourReid),
            _ if meta.id.ends_with(".broken") => Box::new(BrokenDetector),
            _ => Box::new(CliffDetector {
                calls: self.calls.clone(),
                log: self.log.clone(),
            }),
        })
    }
    fn name(&self) -> &str {
        "cliff"
    }
    fn is_inference_capable(&self) -> bool {
        true
    }
}

fn model(id: &str, kind: ModelKind, w: u32, h: u32) -> ModelMetadata {
    ModelMetadata {
        id: id.into(),
        kind,
        execution: ModelExecution::EngineRun,
        input_width: w,
        input_height: h,
        input_format: FrameFormat::Rgb24,
        output_classes: vec!["person".into()],
        model_path: Some("/cliff".into()),
        head: DetectionHead::Yolo8,
    }
}

/// The engine as a follow deployment runs it: tracker and re-id on.
async fn follow_engine() -> (Arc<VisionEngine>, Arc<AtomicUsize>) {
    let (e, calls, _) = logged_follow_engine().await;
    (e, calls)
}

/// [`follow_engine`], with the image size of every detector call.
async fn logged_follow_engine() -> (
    Arc<VisionEngine>,
    Arc<AtomicUsize>,
    Arc<std::sync::Mutex<Vec<(u32, u32)>>>,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let e = VisionEngine::with_tracker_reid(
        Box::new(CliffBackend {
            calls: calls.clone(),
            log: log.clone(),
        }),
        4,
        true,
        TrackerConfig::default(),
        true,
        Some("reid".into()),
        DetectionPolicy::default(),
    );
    e.register_model(model("det", ModelKind::Detection, MODEL_IN, MODEL_IN))
        .await
        .unwrap();
    e.register_model(model("reid", ModelKind::Tracking, 128, 256))
        .await
        .unwrap();
    (e, calls, log)
}

fn frame_with(walker: &BoundingBox) -> Vec<u8> {
    let mut f = BACKGROUND.repeat((W * H) as usize);
    let (x0, y0) = (walker.x as u32, walker.y as u32);
    let (x1, y1) = (
        ((walker.x + walker.width) as u32).min(W),
        ((walker.y + walker.height) as u32).min(H),
    );
    for y in y0..y1 {
        for x in x0..x1 {
            let o = ((y * W + x) * 3) as usize;
            f[o..o + 3].copy_from_slice(&WALKER);
        }
    }
    f
}

/// The frame `frame_id` of a 3 Hz detector (the replays' batch rate).
fn desc(frame_id: u64) -> FrameDescriptor {
    desc_at(frame_id, 1_000_000_000 + frame_id * 333_333_333)
}

fn desc_at(frame_id: u64, ts_ns: u64) -> FrameDescriptor {
    FrameDescriptor {
        v: ados_protocol::framebus::FRAMEBUS_DESCRIPTOR_VERSION,
        camera_id: "main".into(),
        frame_id,
        ts_ns,
        ts_sensor_ns: None,
        exposure_ns: None,
        trigger_seq: None,
        timebase: ados_protocol::framebus::TIMEBASE_HOST,
        width: W,
        height: H,
        format: FrameFormat::Rgb24,
        seq: frame_id,
        slot: 0,
        shm_name: String::new(),
        byte_len: W * H * 3,
        hfov_deg: None,
        mount_pitch_deg: None,
    }
}

fn iou(a: &BoundingBox, b: &BoundingBox) -> f32 {
    super::tracking::bbox_iou(a, b)
}

/// Designate the walker on the first frame of `walk`, as the operator does
/// from the published batch, and replay the rest. Returns the designated id
/// and, per later frame, the designated detection's lock state and box.
async fn replay(
    e: &VisionEngine,
    walk: &[[f32; 4]],
) -> (u64, Vec<(Option<LockState>, BoundingBox)>) {
    let first = e
        .infer_and_publish("det", &desc(0), &frame_with(&bbox(walk[0])))
        .await
        .unwrap();
    let clicked = first.detections[0].clone();
    let id = e.designate("main", &clicked).await.expect("designated");
    let mut out = Vec::new();
    for (i, b) in walk.iter().enumerate().skip(1) {
        let batch = e
            .infer_and_publish("det", &desc(i as u64), &frame_with(&bbox(*b)))
            .await
            .unwrap();
        let held = batch.detections.iter().find(|d| d.track_id == Some(id));
        out.push(match held {
            Some(d) => (d.lock_state, d.bbox.unwrap()),
            None => (None, bbox([0.0; 4])),
        });
    }
    (id, out)
}

/// The stand-in reproduces the failure: on the whole frame alone the walker is
/// gone from the third batch on, so the designated lock coasts and is lost.
#[tokio::test]
async fn whole_frame_detection_loses_the_small_walker() {
    let (e, _) = follow_engine().await;
    let first = e
        .infer_and_publish("det", &desc(0), &frame_with(&bbox(WALK_AWAY[0])))
        .await
        .unwrap();
    let id = e.designate("main", &first.detections[0]).await.unwrap();
    let mut whole_frame_hits = 0;
    let mut lost = false;
    for b in WALK_AWAY.iter().skip(1) {
        // The whole-frame pass alone: the detector's own output, tracked.
        let frame = frame_with(&bbox(*b));
        let dets = e
            .infer("det", &frame, W, H, FrameFormat::Rgb24)
            .await
            .unwrap();
        whole_frame_hits += dets.len();
        let tracked = e
            .apply_tracker("main", dets, &frame, W, H, FrameFormat::Rgb24)
            .await;
        lost |= tracked
            .iter()
            .any(|d| d.track_id == Some(id) && d.lock_state == Some(LockState::Lost));
    }
    assert_eq!(
        whole_frame_hits, 1,
        "only the 130 px frame clears the cliff"
    );
    assert!(lost, "the coast runs out and the lock is lost");
}

/// With the crop pass the designated walker stays locked through the whole
/// walk: never lost, the same id on every batch, and every locked box on the
/// walker. The batches where the camera's pitch throws the walker 240 px from
/// the prediction (6 and 15) are beyond the tracker's association gate whatever
/// the detector finds, so those coast (uncertain), and 7 is the re-confirm
/// frame out of that coast.
#[tokio::test]
async fn crop_pass_keeps_the_small_walker_locked() {
    let (e, _) = follow_engine().await;
    let (id, frames) = replay(&e, &WALK_AWAY).await;
    assert_eq!(frames.len(), WALK_AWAY.len() - 1);
    let mut locked = 0;
    for (i, (state, b)) in frames.iter().enumerate() {
        let truth = bbox(WALK_AWAY[i + 1]);
        assert!(
            matches!(state, Some(LockState::Locked | LockState::Uncertain)),
            "frame {}: designated track {id} is {state:?}",
            i + 1
        );
        if *state == Some(LockState::Locked) {
            locked += 1;
            assert!(
                iou(b, &truth) > 0.5,
                "frame {}: locked box {b:?} is off the walker {truth:?}",
                i + 1
            );
        }
    }
    assert_eq!(locked, 12, "locked on {locked} of {} batches", frames.len());
    // The smallest walker (88 px, well below the 124 px cliff) is still locked.
    assert_eq!(frames[13].0, Some(LockState::Locked));
}

/// The walker is designated at 142 px, where the whole-frame pass still sees
/// it, and at the next batch is already below the whole-frame cliff. The
/// coasting track holds the 142 px box, and a crop scaled for 142 px would not
/// magnify past the whole frame, so the crop must assume the unmeasured
/// subject is shrinking or it never runs and the lock is lost.
#[tokio::test]
async fn crop_pass_finds_a_receding_walker_the_coast_holds_too_large() {
    let walk = [
        [607.0, 245.0, 65.0, 142.0],
        [608.0, 253.0, 59.0, 118.0],
        [608.0, 235.0, 56.0, 116.0],
        [610.0, 229.0, 54.0, 109.0],
        [613.0, 232.0, 52.0, 107.0],
        [617.0, 214.0, 50.0, 102.0],
        [618.0, 222.0, 49.0, 99.0],
        [616.0, 212.0, 47.0, 97.0],
        [619.0, 221.0, 46.0, 93.0],
        [619.0, 181.0, 44.0, 93.0],
        [618.0, 223.0, 43.0, 86.0],
    ];
    let (e, _) = follow_engine().await;
    let (id, frames) = replay(&e, &walk).await;
    for (i, (state, _)) in frames.iter().enumerate() {
        assert!(
            matches!(state, Some(LockState::Locked | LockState::Uncertain)),
            "frame {}: designated track {id} is {state:?}",
            i + 1
        );
    }
    let (state, b) = frames.last().unwrap();
    assert_eq!(*state, Some(LockState::Locked));
    assert!(iou(b, &bbox(walk[10])) > 0.5, "on the walker: {b:?}");
}

/// The crop pass costs a second inference only while a designated track is
/// live and the crop magnifies it; never on an undesignated stream.
#[tokio::test]
async fn crop_pass_runs_only_while_designated() {
    let (e, calls) = follow_engine().await;
    let small = frame_with(&bbox(WALK_AWAY[1]));
    let batch = e.infer_and_publish("det", &desc(0), &small).await.unwrap();
    e.infer_and_publish("det", &desc(1), &small).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "no designation: one pass per frame"
    );

    e.designate("main", &batch.detections[0]).await.unwrap();
    e.infer_and_publish("det", &desc(2), &small).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "designated: whole frame plus crop"
    );

    e.reset_track("main").await;
    e.infer_and_publish("det", &desc(3), &small).await.unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        5,
        "designation dropped: no crop"
    );

    // A subject the whole-frame pass already sees large gets no crop: a crop
    // cannot magnify it past the whole frame's own scale.
    let big = person(bbox([500.0, 200.0, 120.0, 300.0]), 0.9);
    e.designate("main", &big).await.unwrap();
    e.infer_and_publish("det", &desc(4), &frame_with(big.bbox.as_ref().unwrap()))
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 6, "large subject: no crop");

    // The status sidecar counts the one crop pass, which found the walker.
    let status = e.detection_status(&["main".to_string()], 0);
    let main = &status.cameras["main"];
    assert_eq!((main.crop_runs, main.crop_hits), (1, 1));
}

#[test]
fn crop_window_scales_the_subject_to_the_target_height() {
    /// The vertical scale of the whole-frame pass beside the crop.
    const WHOLE: Option<f32> = Some(MODEL_IN as f32 / H as f32);
    use super::crop::crop_window;
    use super::crop::window::{CROP_COAST_SHRINK, CROP_MAX_UPSCALE, CROP_SUBJECT_MODEL_HEIGHT};
    // An 80 px subject: a 400 px square window puts it 128 px tall in a 640
    // input, centred on the box.
    let w = crop_window(
        &bbox([600.0, 300.0, 40.0, 80.0]),
        0.0,
        W,
        H,
        MODEL_IN,
        MODEL_IN,
        WHOLE,
    )
    .unwrap();
    assert!(
        (w.width - 400.0).abs() < 0.01 && (w.height - 400.0).abs() < 0.01,
        "{w:?}"
    );
    assert!((80.0 * MODEL_IN as f32 / w.height - CROP_SUBJECT_MODEL_HEIGHT).abs() < 0.01);
    assert_eq!((w.x, w.y), (420.0, 140.0));

    // Near a corner the window moves inside the frame instead of shrinking.
    let w = crop_window(
        &bbox([2.0, 650.0, 30.0, 60.0]),
        0.0,
        W,
        H,
        MODEL_IN,
        MODEL_IN,
        WHOLE,
    )
    .unwrap();
    assert_eq!((w.x, w.y + w.height), (0.0, H as f32));

    // A tiny subject is magnified at most CROP_MAX_UPSCALE.
    let w = crop_window(
        &bbox([600.0, 300.0, 4.0, 8.0]),
        0.0,
        W,
        H,
        MODEL_IN,
        MODEL_IN,
        WHOLE,
    )
    .unwrap();
    assert!((w.height - MODEL_IN as f32 / CROP_MAX_UPSCALE).abs() < 0.01);

    // A measured subject the whole-frame pass already sees at the target size:
    // no crop beside a whole-frame pass.
    let large = bbox([600.0, 300.0, 70.0, 150.0]);
    assert!(crop_window(&large, 0.0, W, H, MODEL_IN, MODEL_IN, WHOLE).is_none());
    // Without one the crop is the only pass, so it runs whatever the size.
    assert!(crop_window(&large, 0.0, W, H, MODEL_IN, MODEL_IN, None).is_some());
    // The same box after two steps without a measurement is a stale size for
    // a subject that is receding: the crop runs, scaled for the shrunken
    // subject.
    let w = crop_window(&large, 2.0, W, H, MODEL_IN, MODEL_IN, WHOLE).unwrap();
    let expected = 150.0 * CROP_COAST_SHRINK.powi(2);
    assert!((expected * MODEL_IN as f32 / w.height - CROP_SUBJECT_MODEL_HEIGHT).abs() < 0.01);
    // A non-square input keeps its aspect.
    let w = crop_window(
        &bbox([600.0, 300.0, 40.0, 80.0]),
        0.0,
        W,
        H,
        640,
        384,
        WHOLE,
    )
    .unwrap();
    assert!((w.width / w.height - 640.0 / 384.0).abs() < 0.01);
}

/// The walker receding per 100 ms frame, at the 10 Hz the detector now runs
/// at: [`WALK_AWAY`]'s sizes and drift interpolated, without the camera's
/// pitch throws (nothing here moves the track with the camera).
fn walk_at_10_hz() -> Vec<[f32; 4]> {
    let mut out = Vec::new();
    for pair in WALK_AWAY.windows(2) {
        for k in 0..3 {
            let t = k as f32 / 3.0;
            let mut b: [f32; 4] =
                std::array::from_fn(|i| pair[0][i] + (pair[1][i] - pair[0][i]) * t);
            b[1] = 300.0;
            out.push(b);
        }
    }
    out
}

/// While a designated subject is tracked, the detector's batches run only the
/// crop around it, and the whole frame twice a second: at 10 Hz, one batch in
/// five carries a whole-frame pass (with the crop beside it only once the
/// crop magnifies the walker), and the walker stays locked.
#[tokio::test]
async fn crop_primary_runs_the_whole_frame_twice_a_second() {
    let (e, _, log) = logged_follow_engine().await;
    e.configure_crop_primary("det", None, 500_000_000);
    let walk = walk_at_10_hz();
    let at = |i: usize| desc_at(i as u64, 1_000_000_000 + i as u64 * 100_000_000);
    let first = e
        .infer_and_publish("det", &at(0), &frame_with(&bbox(walk[0])))
        .await
        .unwrap();
    let id = e.designate("main", &first.detections[0]).await.unwrap();
    log.lock().unwrap().clear();
    let mut locked = 0;
    let mut windowed = 0;
    let frames = 20;
    for (i, b) in walk.iter().enumerate().skip(1).take(frames) {
        let batch = e
            .infer_and_publish("det", &at(i), &frame_with(&bbox(*b)))
            .await
            .unwrap();
        locked += batch
            .detections
            .iter()
            .filter(|d| d.track_id == Some(id) && d.lock_state == Some(LockState::Locked))
            .count();
        // A crop-only batch names the window it looked in, around the walker.
        if let Some(w) = batch.crop_window {
            windowed += 1;
            let walker = bbox(*b);
            assert!(
                w.x <= walker.x && w.x + w.width >= walker.x + walker.width,
                "frame {i}: window {w:?} misses the walker {walker:?}"
            );
        }
    }
    let calls = log.lock().unwrap().clone();
    let whole = calls.iter().filter(|s| **s == (W, H)).count();
    let crops = calls.iter().filter(|s| **s == (MODEL_IN, MODEL_IN)).count();
    assert_eq!(calls.len(), whole + crops, "{calls:?}");
    // The whole frame ran every fifth batch (its first run is due half a
    // second after the designating batch's).
    assert_eq!(whole, 4, "{whole} whole-frame passes in 2 s");
    assert!(crops >= frames - whole, "{crops} crops in {frames} batches");
    assert_eq!(
        windowed,
        frames - whole,
        "every crop-only batch names its window"
    );
    assert!(
        locked >= frames - 1,
        "locked on {locked} of {frames} batches"
    );
    let status = e.detection_status(&["main".to_string()], 0);
    let b = &status.cameras["main"].batches;
    assert_eq!(b.batches, frames as u64 + 1);
    assert_eq!(b.full_frame_runs, whole as u64 + 1);
}

/// A crop model of its own runs the crop pass at its own input size: the
/// window carries the magnification, so a 320 px crop holds the walker.
#[tokio::test]
async fn a_crop_model_runs_the_crop_at_its_own_input() {
    let (e, _, log) = logged_follow_engine().await;
    e.register_model(model("det.crop", ModelKind::Detection, 320, 320))
        .await
        .unwrap();
    e.configure_crop_primary("det", Some("det.crop".into()), 500_000_000);
    let (id, frames) = replay(&e, &WALK_AWAY[..6]).await;
    assert!(log.lock().unwrap().contains(&(320, 320)));
    assert!(!log.lock().unwrap().contains(&(MODEL_IN, MODEL_IN)));
    let (state, b) = frames[2];
    assert_eq!(state, Some(LockState::Locked), "track {id}");
    assert!(iou(&b, &bbox(WALK_AWAY[3])) > 0.5);
}

/// The crop model reports its own latency, and the detector's is the batch's
/// inference time: a crop-only batch counts its crop, not 0.
#[tokio::test]
async fn a_crop_only_batch_counts_its_crop_in_the_detector_latency() {
    let (e, _) = follow_engine().await;
    e.register_model(model("det.crop", ModelKind::Detection, 320, 320))
        .await
        .unwrap();
    e.configure_crop_primary("det", Some("det.crop".into()), 500_000_000);
    let at = |i: u64| desc_at(i, 1_000_000_000 + i * 100_000_000);
    let first = e
        .infer_and_publish("det", &at(0), &frame_with(&bbox(WALK_AWAY[0])))
        .await
        .unwrap();
    let latency = async |id: &str| {
        let models = e.list_models().await;
        models.iter().find(|m| m.id == id).unwrap().latency_ms
    };
    let whole = latency("det").await;
    e.designate("main", &first.detections[0]).await.unwrap();
    e.infer_and_publish("det", &at(1), &frame_with(&bbox(WALK_AWAY[1])))
        .await
        .unwrap();
    let status = e.detection_status(&["main".to_string()], 0);
    assert_eq!(status.cameras["main"].batches.full_frame_runs, 1);
    // The second batch ran only the crop, so it is the detector's new sample.
    let crop = latency("det.crop").await;
    assert!(crop > 0.0);
    let expected = 0.2 * crop + 0.8 * whole;
    let detector = latency("det").await;
    assert!(
        (detector - expected).abs() < 0.001 * expected,
        "detector {detector} ms, expected {expected} ms"
    );
}

/// A designation asks the capture loop for a batch on the next frame, once.
#[tokio::test]
async fn a_designation_is_taken_once() {
    let (e, _) = follow_engine().await;
    assert!(!e.take_designation("main"));
    e.designate("main", &person(bbox(WALK_AWAY[0]), 0.9))
        .await
        .unwrap();
    assert!(e.take_designation("main"));
    assert!(!e.take_designation("main"));
}

/// The tracker coasts in seconds: at 10 Hz a walker hidden for 2 s is still
/// held (uncertain), where a coast counted in batches (8) would have dropped
/// it after 0.9 s; hidden for 3 s it is lost.
#[tokio::test]
async fn a_ten_hz_lock_coasts_as_long_as_a_three_hz_one() {
    let (e, _) = follow_engine().await;
    let walker = bbox([617.0, 314.0, 67.0, 136.0]);
    let at = |i: u64| desc_at(i, 1_000_000_000 + i * 100_000_000);
    let first = e
        .infer_and_publish("det", &at(0), &frame_with(&walker))
        .await
        .unwrap();
    let id = e.designate("main", &first.detections[0]).await.unwrap();
    e.infer_and_publish("det", &at(1), &frame_with(&walker))
        .await
        .unwrap();
    let empty = BACKGROUND.repeat((W * H) as usize);
    let mut state_at = Vec::new();
    for i in 2..=32u64 {
        let batch = e.infer_and_publish("det", &at(i), &empty).await.unwrap();
        let s = batch
            .detections
            .iter()
            .find(|d| d.track_id == Some(id))
            .and_then(|d| d.lock_state);
        state_at.push((i, s));
    }
    // Hidden from frame 2: at frame 21 (2.0 s) held, by frame 32 (3.1 s) lost.
    assert!(state_at
        .iter()
        .filter(|(i, _)| *i <= 21)
        .all(|(_, s)| *s == Some(LockState::Uncertain)));
    assert!(state_at.iter().any(|(_, s)| *s == Some(LockState::Lost)));
}

#[test]
fn crop_detections_map_back_and_drop_cut_or_other_class() {
    use super::crop::crop_to_frame;
    let window = bbox([420.0, 140.0, 400.0, 400.0]);
    let whole = person(bbox([288.0, 256.0, 64.0, 128.0]), 0.8);
    let cut = person(bbox([0.5, 200.0, 40.0, 100.0]), 0.8);
    let mut other = person(bbox([100.0, 100.0, 50.0, 50.0]), 0.9);
    other.class_label = "car".into();
    let out = crop_to_frame(
        vec![whole, cut, other],
        &window,
        W,
        H,
        MODEL_IN,
        MODEL_IN,
        "person",
    );
    assert_eq!(out.len(), 1);
    let b = out[0].bbox.unwrap();
    assert_eq!((b.x, b.y, b.width, b.height), (600.0, 300.0, 40.0, 80.0));

    // On a window edge that is the frame's edge a box touching it is whole.
    let at_frame_edge = bbox([0.0, 140.0, 400.0, 400.0]);
    let edge = person(bbox([0.0, 200.0, 40.0, 100.0]), 0.8);
    assert_eq!(
        crop_to_frame(
            vec![edge],
            &at_frame_edge,
            W,
            H,
            MODEL_IN,
            MODEL_IN,
            "person"
        )
        .len(),
        1
    );
}

#[test]
fn merge_keeps_one_box_per_subject() {
    use super::crop::merge_crop;
    let mut dets = vec![person(bbox([600.0, 300.0, 40.0, 80.0]), 0.5)];
    // The same subject from the crop, more confident: it replaces the
    // whole-frame box. A second subject joins.
    merge_crop(
        &mut dets,
        vec![
            person(bbox([602.0, 302.0, 38.0, 78.0]), 0.7),
            person(bbox([900.0, 300.0, 40.0, 80.0]), 0.6),
        ],
    );
    assert_eq!(dets.len(), 2);
    assert_eq!(dets[0].confidence, 0.7);
    // A less confident duplicate is dropped.
    merge_crop(
        &mut dets,
        vec![person(bbox([601.0, 301.0, 40.0, 80.0]), 0.1)],
    );
    assert_eq!(dets.len(), 2);
    assert_eq!(dets[0].confidence, 0.7);
}

/// A crop model that loads but fails every run costs only the crop: each
/// batch it would have run alone runs the whole frame instead, so no batch
/// reads as an empty window and the lock holds.
#[tokio::test]
async fn a_crop_model_that_fails_every_run_falls_back_to_the_whole_frame() {
    let (e, _) = follow_engine().await;
    e.register_model(model("det.broken", ModelKind::Detection, 320, 320))
        .await
        .unwrap();
    e.configure_crop_primary("det", Some("det.broken".into()), 500_000_000);
    let at = |i: u64| desc_at(i, 1_000_000_000 + i * 100_000_000);
    let walker = |i: u64| bbox([600.0 + i as f32 * 4.0, 300.0, 70.0, 200.0]);
    let first = e
        .infer_and_publish("det", &at(0), &frame_with(&walker(0)))
        .await
        .unwrap();
    let id = e.designate("main", &first.detections[0]).await.unwrap();
    for i in 1..12 {
        let batch = e
            .infer_and_publish("det", &at(i), &frame_with(&walker(i)))
            .await
            .unwrap();
        assert_eq!(batch.crop_window, None, "frame {i}: {batch:?}");
        if i >= 2 {
            assert!(
                batch
                    .detections
                    .iter()
                    .any(|d| d.track_id == Some(id) && d.lock_state == Some(LockState::Locked)),
                "frame {i}: {batch:?}"
            );
        }
    }
}

/// Two crop-only batches in a row that leave the designated track coasting
/// add the whole frame to the next batch, and the count starts again: while
/// the subject stays lost the whole frame runs on every third batch, never
/// on every batch (a whole pass costs several crops, and on a small subject
/// it finds nothing: running it every batch halved the crop rate of a bench
/// take and its lock never confirmed). After the re-association the crop is
/// primary again. The status counts each pass's hits on the subject.
#[tokio::test]
async fn crop_misses_while_coasting_add_the_whole_frame_every_third_batch() {
    let (e, _, log) = logged_follow_engine().await;
    // The whole frame's own interval never comes due in this replay.
    e.configure_crop_primary("det", None, 10_000_000_000);
    let at = |i: u64| desc_at(i, 1_000_000_000 + i * 100_000_000);
    let walker = |i: u64| bbox([600.0 + i as f32 * 4.0, 300.0, 70.0, 200.0]);
    let hidden = bbox([0.0; 4]);
    let first = e
        .infer_and_publish("det", &at(0), &frame_with(&walker(0)))
        .await
        .unwrap();
    e.designate("main", &first.detections[0]).await.unwrap();
    // Seen, seen, then hidden for six batches, then seen again.
    let seen = [
        true, true, false, false, false, false, false, false, true, true,
    ];
    let mut whole = Vec::new();
    for (k, &visible) in seen.iter().enumerate() {
        let i = k as u64 + 1;
        log.lock().unwrap().clear();
        let b = if visible { walker(i) } else { hidden };
        e.infer_and_publish("det", &at(i), &frame_with(&b))
            .await
            .unwrap();
        whole.push(log.lock().unwrap().contains(&(W, H)));
    }
    assert_eq!(
        whole,
        [false, false, false, false, true, false, false, true, false, false],
        "whole-frame pass per batch"
    );
    let status = e.detection_status(&["main".to_string()], 0);
    let c = &status.cameras["main"];
    assert_eq!((c.subject_full_runs, c.subject_full_hits), (2, 0));
    assert!(c.crop_runs >= 8 && c.crop_hits >= 4, "{c:?}");
}

/// The detector's decode path maps a box the model reports in its
/// letterboxed input back onto the person in the frame: on a whole 16:9
/// frame (padded top and bottom), on a square crop window (no pad) and on a
/// window the frame clamped to a non-square shape (padded), through the crop
/// pass's mapping back to the frame.
#[test]
fn the_decode_path_maps_letterboxed_boxes_back_onto_the_frame() {
    use ados_vision::yolo::{decode, Letterbox};
    let truth = bbox([612.0, 321.0, 65.0, 124.0]);
    // One YOLOv8 candidate (rows cx, cy, w, h, person) at `b` in input pixels.
    let output = |b: BoundingBox| {
        vec![
            b.x + b.width / 2.0,
            b.y + b.height / 2.0,
            b.width,
            b.height,
            0.9,
        ]
    };
    let close = |got: BoundingBox| {
        let d = [
            got.x - truth.x,
            got.y - truth.y,
            got.width - truth.width,
            got.height - truth.height,
        ];
        assert!(d.iter().all(|v| v.abs() < 0.05), "{got:?} vs {truth:?}");
    };
    let meta = model("det", ModelKind::Detection, 640, 640);
    let whole =
        crate::backend::detector_decode_params(&meta, W, H, None, W, H, 0.25, 0.45).unwrap();
    let lb = Letterbox::fit(W as f32, H as f32, 640, 640);
    assert!((lb.pad_y - 140.0).abs() < 1e-3);
    let found = decode(&output(lb.to_input(&truth)), 5, 1, &whole);
    close(found[0].bbox.unwrap());

    let crop_meta = model("det.crop", ModelKind::Detection, 320, 320);
    for window in [
        bbox([480.0, 220.0, 320.0, 320.0]),
        bbox([200.0, 0.0, 1000.0, 720.0]),
    ] {
        let p = crate::backend::detector_decode_params(
            &crop_meta,
            W,
            H,
            Some(&window),
            320,
            320,
            0.25,
            0.45,
        )
        .unwrap();
        let in_window = bbox([
            truth.x - window.x,
            truth.y - window.y,
            truth.width,
            truth.height,
        ]);
        let lb = Letterbox::fit(window.width, window.height, 320, 320);
        let found = decode(&output(lb.to_input(&in_window)), 5, 1, &p);
        let back = super::crop::crop_to_frame(found, &window, W, H, 320, 320, "person");
        assert_eq!(back.len(), 1, "window {window:?}");
        close(back[0].bbox.unwrap());
    }
}

/// A detector reporting one person at 0.3 and one at 0.5 on whatever it is
/// handed.
struct TwoConfidences;

impl LoadedModel for TwoConfidences {
    fn infer(&self, _: &[u8], _: u32, _: u32, _: FrameFormat) -> Result<Vec<Detection>> {
        Ok(vec![
            person(bbox([10.0, 10.0, 20.0, 40.0]), 0.3),
            person(bbox([60.0, 10.0, 20.0, 40.0]), 0.5),
        ])
    }
}

struct TwoConfidencesBackend;

impl VisionBackend for TwoConfidencesBackend {
    fn load(&self, _: &ModelMetadata) -> Result<Box<dyn LoadedModel>> {
        Ok(Box::new(TwoConfidences))
    }
    fn name(&self) -> &str {
        "two-confidences"
    }
    fn is_inference_capable(&self) -> bool {
        true
    }
}

/// A whole-frame pass publishes the boxes at `vision.whole_frame_conf` (0.45
/// by default) and up, a crop window those at `vision.confidence_threshold`
/// (0.25), and a plugin's own inference returns the latter too. What a pass
/// finds below its threshold goes to the tracker alone.
#[tokio::test]
async fn each_pass_keeps_the_boxes_at_its_own_threshold() {
    let e = VisionEngine::with_tracker_reid(
        Box::new(TwoConfidencesBackend),
        4,
        true,
        TrackerConfig::default(),
        false,
        None,
        DetectionPolicy::default(),
    );
    e.register_model(model("det", ModelKind::Detection, MODEL_IN, MODEL_IN))
        .await
        .unwrap();
    let frame = BACKGROUND.repeat((W * H) as usize);
    let confs = |found: Vec<Detection>| found.iter().map(|d| d.confidence).collect::<Vec<_>>();
    let whole = e
        .run_pass("det", &frame, W, H, FrameFormat::Rgb24, None)
        .await
        .unwrap();
    let whole = whole.result.unwrap();
    assert_eq!(confs(whole.detections), vec![0.5]);
    assert_eq!(confs(whole.weak), vec![0.3]);
    let window = bbox([400.0, 100.0, 400.0, 400.0]);
    let crop = e
        .run_pass("det", &frame, W, H, FrameFormat::Rgb24, Some(&window))
        .await
        .unwrap();
    let crop = crop.result.unwrap();
    assert_eq!(confs(crop.detections), vec![0.3, 0.5]);
    assert!(crop.weak.is_empty());
    let plugin = e
        .run_model(None, "det", &frame, W, H, FrameFormat::Rgb24)
        .await
        .unwrap();
    assert_eq!(confs(plugin), vec![0.3, 0.5]);
}

/// A simulated camera's frames carry the simulator's time beside the host's
/// capture time, and the tracker steps on the simulator's. The crop window
/// must come from the same clock: planned on the host's (here 850 s ahead of
/// the sim), the prediction ran the track's velocity over the longest step and
/// the window landed hundreds of pixels off the walker (in a simulated forest
/// walk the walker was inside the window on 9 of 55 crop batches and the lock
/// read `uncertain` on most batches).
#[tokio::test]
async fn a_simulated_frame_plans_its_crop_on_the_simulators_clock() {
    let (e, _, _) = logged_follow_engine().await;
    e.configure_crop_primary("det", None, 500_000_000);
    // Crossing the picture at 120 px/s: a prediction run over the wrong clock
    // carries it far off the walker.
    let walk: Vec<[f32; 4]> = (0..24)
        .map(|i| [300.0 + 12.0 * i as f32, 260.0, 70.0, 200.0])
        .collect();
    let at = |i: usize| {
        let mut d = desc_at(i as u64, 900_000_000_000 + i as u64 * 100_000_000);
        d.ts_sensor_ns = Some(50_000_000_000 + i as u64 * 100_000_000);
        d.timebase = ados_protocol::framebus::TIMEBASE_SIM;
        d
    };
    let first = e
        .infer_and_publish("det", &at(0), &frame_with(&bbox(walk[0])))
        .await
        .unwrap();
    let id = e.designate("main", &first.detections[0]).await.unwrap();
    let (mut locked, mut windowed) = (0, 0);
    let frames = 20;
    for (i, b) in walk.iter().enumerate().skip(1).take(frames) {
        let batch = e
            .infer_and_publish("det", &at(i), &frame_with(&bbox(*b)))
            .await
            .unwrap();
        locked += batch
            .detections
            .iter()
            .filter(|d| d.track_id == Some(id) && d.lock_state == Some(LockState::Locked))
            .count();
        if let Some(w) = batch.crop_window {
            windowed += 1;
            let walker = bbox(*b);
            assert!(
                w.x <= walker.x
                    && w.x + w.width >= walker.x + walker.width
                    && w.y <= walker.y
                    && w.y + w.height >= walker.y + walker.height,
                "frame {i}: window {w:?} misses the walker {walker:?}"
            );
        }
    }
    assert!(windowed >= frames / 2, "{windowed} crop-only batches");
    assert!(
        locked >= frames - 1,
        "locked on {locked} of {frames} batches"
    );
}
