use super::*;

const WIDE: f32 = 16.0 / 9.0;

fn att(roll: f32, pitch: f32, yaw: f32) -> Attitude {
    Attitude { roll, pitch, yaw }
}

#[test]
fn a_forward_camera_puts_a_point_ahead_at_the_centre_and_right_to_the_right() {
    let p = CameraGeometry::fixed(70.0, 0.0).projector(WIDE);
    let (z, u, v) = p.project([10.0, 0.0, 0.0]).unwrap();
    assert!((z - 10.0).abs() < 1e-4 && (u - 0.5).abs() < 1e-6 && (v - 0.5).abs() < 1e-6);
    let (_, u, _) = p.project([10.0, 2.0, 0.0]).unwrap();
    assert!(u > 0.5);
    // At the edge of a 70 degree field of view.
    let edge = 10.0 * 35f32.to_radians().tan();
    let (_, u, _) = p.project([10.0, edge, 0.0]).unwrap();
    assert!((u - 1.0).abs() < 1e-4);
    assert!(p.project([-1.0, 0.0, 0.0]).is_none());
}

#[test]
fn a_belly_camera_sees_the_point_below_at_the_centre_with_the_nose_at_the_top() {
    let p = CameraGeometry::fixed(90.0, 90.0).projector(4.0 / 3.0);
    let (z, u, v) = p.project([0.0, 0.0, 5.0]).unwrap();
    assert!((z - 5.0).abs() < 1e-4 && (u - 0.5).abs() < 1e-5 && (v - 0.5).abs() < 1e-5);
    let (_, _, v) = p.project([1.0, 0.0, 5.0]).unwrap();
    assert!(v < 0.5, "a point ahead is toward the top");
}

#[test]
fn the_ray_inverts_the_projection() {
    let p = CameraGeometry::fixed(80.0, 30.0).projector(WIDE);
    let pt = [6.0, -1.5, 2.0];
    let (z, u, v) = p.project(pt).unwrap();
    let r = p.ray(u, v);
    for i in 0..3 {
        assert!((r[i] * z - pt[i]).abs() < 1e-3);
    }
}

/// The world point and the pixels every consumer of a camera pose agrees on.
#[test]
fn the_known_point_lands_on_the_known_pixel() {
    #[derive(serde::Deserialize)]
    struct Known {
        frame: [f32; 2],
        vehicle_ned: [f32; 3],
        point_ned: [f32; 3],
        cases: Vec<Case>,
    }
    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        attitude: [f32; 3],
        pose: CameraPose,
        image: [f32; 2],
        depth_m: f32,
    }
    let k: Known = serde_json::from_str(include_str!(
        "../../../ados-protocol/tests/fixtures/camera_pose_known_point.json"
    ))
    .unwrap();
    for c in &k.cases {
        let a = att(c.attitude[0], c.attitude[1], c.attitude[2]);
        let proj = CameraGeometry::of(&c.pose, Some(&a))
            .unwrap()
            .projector(k.frame[0] / k.frame[1]);
        let offset = [0, 1, 2].map(|i| k.point_ned[i] - k.vehicle_ned[i]);
        let (z, u, v) = proj.project(mat_t_vec(&body_to_ned(&a), offset)).unwrap();
        assert!(
            (u - c.image[0]).abs() < 1e-4 && (v - c.image[1]).abs() < 1e-4,
            "{}: ({u}, {v})",
            c.name
        );
        assert!((z - c.depth_m).abs() < 1e-3, "{}: {z}", c.name);
        // And back out along the ray.
        let ray = proj.ray_ned(u, v, &a);
        for i in 0..3 {
            assert!((ray[i] * z - offset[i]).abs() < 1e-3, "{}", c.name);
        }
    }
}

#[test]
fn a_camera_with_no_usable_pose_has_no_geometry() {
    let level = Attitude::default();
    let good = CameraPose::fixed("main", 1, -20.0, 80.0);
    // Fixed to the body: the vehicle's attitude does not matter.
    let g = CameraGeometry::of(&good, None).unwrap();
    assert!((g.pitch_down_deg() - 20.0).abs() < 1e-3);
    let uncalibrated = CameraPose {
        calibrated: false,
        ..good.clone()
    };
    assert!(CameraGeometry::of(&uncalibrated, Some(&level)).is_none());
    let gimbal = CameraPose {
        gimbal: true,
        stabilised: true,
        ..good
    };
    assert!(CameraGeometry::of(&gimbal, Some(&level)).is_some());
    assert!(
        CameraGeometry::of(&gimbal, None).is_none(),
        "a stabilised camera needs the attitude it is held against"
    );
    let silent = CameraPose {
        pitch_deg: None,
        yaw_deg: None,
        ..gimbal
    };
    assert!(CameraGeometry::of(&silent, Some(&level)).is_none());
}

#[test]
fn a_long_zoom_is_not_widened() {
    let p = CameraGeometry::fixed(3.0, 0.0).projector(WIDE);
    let (_, u, _) = p
        .project([100.0, 100.0 * 1.5f32.to_radians().tan(), 0.0])
        .unwrap();
    assert!((u - 1.0).abs() < 1e-3, "{u}");
}

#[test]
fn mounts_give_the_tap_camera_the_primary_entry() {
    let text = "cameras:\n  - id: front\n    role: primary\n    fov_deg: 82.5\n    mount_pitch_deg: -20\n  - id: belly\n    mount_pitch_deg: -90\n  - nonsense\n";
    let mounts = mounts_from_config(text);
    let front = CameraMount {
        fov_deg: Some(82.5),
        mount_pitch_deg: Some(-20.0),
    };
    assert_eq!(mounts["front"], front);
    assert_eq!(mounts["main"], front);
    assert_eq!(mounts["belly"].fov_deg, None);
    assert_eq!(
        mounts_from_config(": not yaml ["),
        HashMap::from([("main".to_string(), CameraMount::default())])
    );
}

#[test]
fn a_turn_moves_the_line_of_sight_across_the_image() {
    let p = CameraGeometry::fixed(87.0, 15.0).projector(WIDE);
    let level = att(0.0, 0.0, 1.0);
    // The nose pitches 0.2 rad down: what was at the centre is now above
    // it by the focal length times tan(0.2).
    let (u, v) = p
        .turned(0.5, 0.5, &level, &p, &att(0.0, -0.2, 1.0))
        .unwrap();
    let fy = 0.5 / 43.5f32.to_radians().tan() * WIDE;
    assert!((u - 0.5).abs() < 1e-5);
    assert!((v - (0.5 - fy * 0.2f32.tan())).abs() < 1e-4, "{v}");
    // A level camera yawing right sees the scene go left.
    let p0 = CameraGeometry::fixed(87.0, 0.0).projector(WIDE);
    let (u, v) = p0
        .turned(0.5, 0.5, &level, &p0, &att(0.0, 0.0, 1.1))
        .unwrap();
    let fx = 0.5 / 43.5f32.to_radians().tan();
    assert!((u - (0.5 - fx * 0.1f32.tan())).abs() < 1e-4 && (v - 0.5).abs() < 1e-5);
    // No turn, no move; and there and back again is where it started.
    let a = att(0.05, -0.1, 2.0);
    let b = att(-0.08, 0.15, 2.3);
    let (u, v) = p.turned(0.3, 0.7, &a, &p, &a).unwrap();
    assert!((u - 0.3).abs() < 1e-5 && (v - 0.7).abs() < 1e-5);
    let (u1, v1) = p.turned(0.3, 0.7, &a, &p, &b).unwrap();
    let (u, v) = p.turned(u1, v1, &b, &p, &a).unwrap();
    assert!((u - 0.3).abs() < 1e-4 && (v - 0.7).abs() < 1e-4);
    // Turned all the way round, the line of sight is behind the camera.
    assert!(p
        .turned(0.5, 0.5, &level, &p, &att(0.0, 0.0, 1.0 + 3.0))
        .is_none());
}

#[test]
fn a_stabilised_camera_does_not_move_with_the_vehicle() {
    let pose = CameraPose {
        gimbal: true,
        stabilised: true,
        yaw_frame: YawFrame::Earth,
        yaw_deg: Some(40.0),
        ..CameraPose::fixed("main", 1, -20.0, 80.0)
    };
    let (from, to) = (att(0.0, 0.0, 0.7), att(0.2, -0.3, 1.1));
    let a = CameraGeometry::of(&pose, Some(&from))
        .unwrap()
        .projector(WIDE);
    let b = CameraGeometry::of(&pose, Some(&to))
        .unwrap()
        .projector(WIDE);
    let (u, v) = a.turned(0.3, 0.6, &from, &b, &to).unwrap();
    assert!(
        (u - 0.3).abs() < 1e-4 && (v - 0.6).abs() < 1e-4,
        "({u}, {v})"
    );
}
