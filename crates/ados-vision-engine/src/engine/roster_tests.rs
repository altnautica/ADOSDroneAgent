use ados_protocol::camera_pose::{CameraPose, CameraPoses};
use ados_protocol::framebus::FrameFormat;

use super::*;
use crate::engine::tests::engine;
use crate::ring::FrameTiming;

fn gimbal_pose(stamp_ms: u64, pitch_deg: f32) -> CameraPose {
    CameraPose {
        gimbal: true,
        stabilised: true,
        ..CameraPose::fixed("pose-cam", stamp_ms * 1_000_000, pitch_deg, 60.0)
    }
}

fn pitch_of(batch: &DetectionBatch) -> Option<f32> {
    batch.camera_pose.as_ref().and_then(|p| p.pitch_deg)
}

/// A batch says where its camera pointed when the frame was exposed, not where
/// it points by the time the model has run; and nothing for a frame no pose
/// covers.
#[tokio::test]
async fn a_batch_carries_the_camera_pose_at_its_frame_exposure() {
    let e = engine();
    for (ms, pitch) in [(1_000, -10.0), (1_100, -20.0), (1_200, -60.0)] {
        e.camera_poses()
            .push_all(CameraPoses::new(vec![gimbal_pose(ms, pitch)]));
    }
    let frame = |ts_ms: u64| FrameTiming::host(ts_ms * 1_000_000);
    let desc = e
        .publish_frame(
            "pose-cam",
            1,
            frame(1_050),
            8,
            8,
            FrameFormat::Rgb24,
            &[0u8; 192],
        )
        .await
        .unwrap();
    let batch = e.detection_batch("m", &desc, Vec::new());
    assert!((pitch_of(&batch).unwrap() + 15.0).abs() < 1e-3, "{batch:?}");
    let late = e
        .publish_frame(
            "pose-cam",
            2,
            frame(3_000),
            8,
            8,
            FrameFormat::Rgb24,
            &[0u8; 192],
        )
        .await
        .unwrap();
    let batch = e.detection_batch("m", &late, Vec::new());
    assert_eq!(batch.camera_pose, None);
}

/// Where a camera points is this host's to say, not the plugin's that
/// published the batch.
#[test]
fn a_published_batch_is_stamped_with_this_hosts_camera_pose() {
    let e = engine();
    let now_ms = ados_protocol::framebus::mono_ns() / 1_000_000;
    let batch = |ts_ms: i64| DetectionBatch {
        v: VISION_DETECTION_VERSION,
        model_id: "plugin/offload".into(),
        camera_id: "pose-cam".into(),
        frame_id: 1,
        ts_ms,
        ts_sensor_ms: None,
        camera_pose: Some(CameraPose::fixed("pose-cam", 1, 0.0, 120.0)),
        frame_width: 1280,
        frame_height: 720,
        crop_window: None,
        detections: Vec::new(),
    };
    let stamped = |ts_ms: i64| {
        let mut b = batch(ts_ms);
        e.stamp_camera_pose(&mut b);
        b
    };
    // No pose known: the claim does not stand.
    assert_eq!(stamped(now_ms as i64).camera_pose, None);
    // A gimballed camera, only at an exposure on this host's clock.
    e.camera_poses()
        .push_all(CameraPoses::new(vec![gimbal_pose(now_ms, -40.0)]));
    let elsewhere = 1_700_000_000_000;
    assert_eq!(pitch_of(&stamped(now_ms as i64)), Some(-40.0));
    assert_eq!(stamped(elsewhere).camera_pose, None);
    // One fixed to the airframe points the same way whenever it was.
    let fixed = CameraPose::fixed("pose-cam", (now_ms + 1) * 1_000_000, -15.0, 80.0);
    e.camera_poses().push_all(CameraPoses::new(vec![fixed]));
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(pitch_of(&stamped(elsewhere)), Some(-15.0));
}
