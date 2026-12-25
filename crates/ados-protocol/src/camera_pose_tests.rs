use super::*;

/// One world point seen by differently pointed cameras, with where it lands in
/// the image: the vision engine and the AR layer read the same file.
#[derive(serde::Deserialize)]
struct Known {
    frame: [f64; 2],
    vehicle_ned: [f64; 3],
    point_ned: [f64; 3],
    cases: Vec<Case>,
}

#[derive(serde::Deserialize)]
struct Case {
    name: String,
    attitude: [f64; 3],
    pose: CameraPose,
    image: [f64; 2],
    depth_m: f64,
}

#[test]
fn the_ray_through_the_known_pixel_meets_the_known_point() {
    let k: Known = serde_json::from_str(include_str!(
        "../tests/fixtures/camera_pose_known_point.json"
    ))
    .unwrap();
    assert!(k.cases.len() >= 5);
    for c in &k.cases {
        let ray = c
            .pose
            .ray_ned(c.image[0], c.image[1], k.frame[0] / k.frame[1], c.attitude)
            .unwrap();
        for i in 0..3 {
            let at = k.vehicle_ned[i] + c.depth_m * ray[i];
            assert!(
                (at - k.point_ned[i]).abs() < 1e-3,
                "{}: axis {i} at {at}",
                c.name
            );
        }
    }
}

fn gimbal(stamp_ms: u64, pitch: f32, yaw: f32) -> CameraPose {
    CameraPose {
        gimbal: true,
        stabilised: true,
        yaw_frame: YawFrame::Earth,
        yaw_deg: Some(yaw),
        ..CameraPose::fixed("main", stamp_ms * 1_000_000, pitch, 60.0)
    }
}

#[test]
fn a_record_round_trips_and_another_version_is_refused() {
    let silent = CameraPose {
        pitch_deg: None,
        yaw_deg: None,
        ..gimbal(5, 0.0, 0.0)
    };
    let rec = CameraPoses::new(vec![
        CameraPose::fixed("belly", 7, -90.0, 70.0),
        silent.clone(),
    ]);
    let bytes = rec.to_msgpack().unwrap();
    assert!(bytes.len() < CAMERA_POSE_MAX_BYTES);
    assert_eq!(CameraPoses::from_msgpack(&bytes).unwrap(), rec);
    let other = CameraPoses {
        v: CAMERA_POSE_VERSION + 1,
        ..rec
    };
    assert!(matches!(
        CameraPoses::from_msgpack(&other.to_msgpack().unwrap()),
        Err(CameraPoseError::Version(_))
    ));
    // The names and values consumers in other languages read.
    let json = serde_json::to_value(&silent).unwrap();
    assert_eq!(json["yaw_frame"], "earth");
    assert!(json["pitch_deg"].is_null() && json["zoom"] == 1.0);
}

#[test]
fn nothing_is_placed_with_an_uncalibrated_or_silent_camera() {
    let good = CameraPose::fixed("main", 1, -20.0, 70.0);
    assert!(good.usable());
    let bad = [
        CameraPose {
            calibrated: false,
            ..good.clone()
        },
        CameraPose {
            pitch_deg: None,
            ..good.clone()
        },
        CameraPose {
            yaw_deg: None,
            ..good.clone()
        },
        CameraPose {
            hfov_deg: None,
            ..good.clone()
        },
        CameraPose {
            hfov_deg: Some(0.0),
            ..good.clone()
        },
    ];
    for p in bad {
        assert!(!p.usable(), "{p:?}");
        assert!(p.camera_to_ned([0.0; 3]).is_none(), "{p:?}");
        assert!(p.ray_ned(0.5, 0.5, 1.5, [0.0; 3]).is_none(), "{p:?}");
    }
    assert!(good.camera_to_ned([f64::NAN, 0.0, 0.0]).is_none());
}

#[test]
fn the_pose_is_read_at_the_exposure_not_now() {
    let mut h = PoseHistory::default();
    for (ms, pitch, yaw) in [(1_000, -10.0, 170.0), (1_100, -20.0, -170.0)] {
        h.push(gimbal(ms, pitch, yaw));
    }
    let mid = h.at("main", 1_050_000_000).unwrap();
    assert_eq!(mid.stamp_ns, 1_050_000_000);
    assert!((mid.pitch_deg.unwrap() + 15.0).abs() < 1e-3);
    // Yaw goes the short way across south.
    assert!((mid.yaw_deg.unwrap().abs() - 180.0).abs() < 1e-3);
    // The newest stands for a moment; nothing is known before the oldest.
    assert_eq!(h.at("main", 1_300_000_000).unwrap().pitch_deg, Some(-20.0));
    assert!(h.at("main", 1_400_000_000).is_none());
    assert!(h.at("main", 999_000_000).is_none());
    assert!(h.at("other", 1_050_000_000).is_none());
}

#[test]
fn a_silent_gimbal_covers_no_frame() {
    let mut h = PoseHistory::default();
    h.push(gimbal(1_000, -10.0, 0.0));
    h.push(CameraPose {
        pitch_deg: None,
        yaw_deg: None,
        ..gimbal(2_000, 0.0, 0.0)
    });
    assert!(h.at("main", 1_500_000_000).is_none());
    assert!(!h.at("main", 2_050_000_000).unwrap().usable());
}

#[test]
fn a_fixed_camera_stands_between_its_slow_records() {
    let mut h = PoseHistory::default();
    h.push(CameraPose::fixed("main", 1_000_000_000, -15.0, 80.0));
    h.push(CameraPose::fixed("main", 1_500_000_000, -15.0, 80.0));
    assert!(h.at("main", 1_250_000_000).unwrap().usable());
    assert!(h.at("main", 4_000_000_000).is_some());
    assert!(h.at("main", 5_000_000_000).is_none());
    // A camera taken out of the roster is forgotten.
    h.push_all(CameraPoses::new(vec![CameraPose::fixed(
        "down", 1, -90.0, 70.0,
    )]));
    assert!(h.at("main", 1_250_000_000).is_none());
}
