use super::*;
use crate::backend::DenseMap;
use crate::ring::FrameTiming;
use ados_protocol::framebus::{BoundingBox, DetectionHead, ModelKind};
use ados_protocol::vision_rpc::DemandKind;

const W: u32 = 64;
const H: u32 = 48;

/// A backend that, like the real ones, takes `rgb24` only, and finds one
/// person on a red frame.
struct RgbOnly;

fn check(frame: &[u8], w: u32, h: u32, f: FrameFormat) -> Result<()> {
    if f != FrameFormat::Rgb24 || frame.len() != f.frame_bytes(w, h) {
        return Err(anyhow!("got {f:?}, {} bytes", frame.len()));
    }
    if frame[0] < 200 || frame[1] > 50 || frame[2] > 50 {
        return Err(anyhow!("not red: {:?}", &frame[..3]));
    }
    Ok(())
}

impl LoadedModel for RgbOnly {
    fn infer(&self, frame: &[u8], w: u32, h: u32, f: FrameFormat) -> Result<Vec<Detection>> {
        check(frame, w, h, f)?;
        Ok(vec![Detection {
            bbox: Some(BoundingBox {
                x: 8.0,
                y: 8.0,
                width: 16.0,
                height: 24.0,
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
        }])
    }

    fn infer_dense(&self, frame: &[u8], w: u32, h: u32, f: FrameFormat) -> Result<DenseMap> {
        check(frame, w, h, f)?;
        crate::backend::MockBackend
            .load(&model("dense"))?
            .infer_dense(frame, w, h, f)
    }
}

impl VisionBackend for RgbOnly {
    fn load(&self, _meta: &ModelMetadata) -> Result<Box<dyn LoadedModel>> {
        Ok(Box::new(RgbOnly))
    }
    fn name(&self) -> &str {
        "rgb-only"
    }
}

fn model(id: &str) -> ModelMetadata {
    ModelMetadata {
        id: id.into(),
        kind: ModelKind::Detection,
        execution: ModelExecution::EngineRun,
        input_width: 32,
        input_height: 32,
        input_format: FrameFormat::Rgb24,
        output_classes: vec!["person".into()],
        model_path: Some("/tmp/fixed".into()),
        head: DetectionHead::Yolo8,
    }
}

/// A red frame as a ribbon camera's frame bus carries it.
fn red_yuv() -> Vec<u8> {
    let px = (W * H) as usize;
    let mut f = vec![81u8; px];
    f.resize(px + px / 4, 90);
    f.resize(px + px / 2, 240);
    f
}

async fn publish(e: &VisionEngine, id: u64, data: &[u8]) -> FrameDescriptor {
    e.publish_frame(
        "main",
        id,
        FrameTiming::host(id * 100_000_000),
        W,
        H,
        FrameFormat::Yuv420p,
        data,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn a_yuv_camera_is_detected_tracked_and_embedded_like_an_rgb_one() {
    let e = VisionEngine::with_tracker_reid(
        Box::new(RgbOnly),
        4,
        true,
        TrackerConfig::default(),
        false,
        None,
        DetectionPolicy::default(),
    );
    e.register_model(model("det")).await.unwrap();
    let _wants = e.request_embeddings();
    let frame = red_yuv();
    let mut last = None;
    for i in 1..=5 {
        let desc = publish(&e, i, &frame).await;
        assert_eq!(desc.format, FrameFormat::Yuv420p, "the bus keeps the YUV");
        last = Some(e.infer_and_publish("det", &desc, &frame).await.unwrap());
    }
    let batch = last.unwrap();
    assert_eq!((batch.frame_width, batch.frame_height), (W, H));
    let person = &batch.detections[0];
    assert!(person.track_id.is_some());
    // The colour histogram reads RGB pixels only.
    let attrs = person.attributes.as_ref().unwrap();
    assert!(attrs.contains_key(EMBEDDING_ATTR));
    // One buffer served every frame.
    assert_eq!(e.rgb_pool.lock().unwrap().allocations(), 1);

    // A plugin's own inference on the published frame.
    let found = e
        .infer_for("com.example.a", "det", &frame, W, H, FrameFormat::Yuv420p)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
}

#[tokio::test]
async fn a_yuv_camera_runs_depth() {
    let e = VisionEngine::new(Box::new(RgbOnly), 4);
    e.register_model(ModelMetadata {
        kind: ModelKind::Depth,
        ..model("dense")
    })
    .await
    .unwrap();
    e.configure_depth(DepthSetup {
        model_id: Some("dense".into()),
        unavailable: None,
        interval_ms: 500,
    });
    e.request_demand(DemandKind::Depth, "main", "operator", 6_000, e.now_ms());
    let frame = red_yuv();
    let desc = publish(&e, 1, &frame).await;
    assert!(e.run_depth(&desc, &frame, 1_000).await.unwrap().is_some());
}
