use super::*;
use ados_protocol::camera_pose::YawFrame;
use std::f64::consts::FRAC_PI_2;

fn level() -> Pose {
    Pose {
        ned: [0.0, 0.0, -10.0],
        roll: 0.0,
        pitch: 0.0,
        yaw: 0.0,
    }
}

/// A 90 degree camera pitched by `pitch_deg`.
fn fixed(pitch_deg: f32) -> CameraPose {
    CameraPose::fixed("main", 1, pitch_deg, 90.0)
}

fn view(pose: CameraPose, vehicle: &Pose) -> View {
    let cam = Camera {
        w: 1280.0,
        h: 720.0,
        pose,
    };
    View::new(&cam, vehicle).expect("a usable pose")
}

fn near(p: [f64; 2], q: [f64; 2], tol: f64) -> bool {
    (p[0] - q[0]).abs() < tol && (p[1] - q[1]).abs() < tol
}

#[test]
fn ten_metres_ahead_level_is_the_centre() {
    let p = view(fixed(0.0), &level())
        .project([10.0, 0.0, -10.0])
        .unwrap();
    assert!(near(p, [0.5, 0.5], 1e-9), "{p:?}");
}

#[test]
fn one_metre_down_projects_below_centre() {
    let p = view(fixed(0.0), &level())
        .project([10.0, 0.0, -9.0])
        .unwrap();
    // fx = 640 / tan 45 = 640; v = 360 + 640 * 1 / 10 = 424 px.
    assert!(near(p, [0.5, 424.0 / 720.0], 1e-9), "{p:?}");
}

#[test]
fn behind_the_camera_is_none() {
    let v = view(fixed(0.0), &level());
    assert!(v.project([-10.0, 0.0, -10.0]).is_none());
}

#[test]
fn a_belly_camera_looks_down() {
    let v = view(fixed(-90.0), &level());
    let p = v.project([0.0, 0.0, 0.0]).unwrap();
    assert!(near(p, [0.5, 0.5], 1e-9), "{p:?}");
    // North of the drone is the top of a belly image.
    let north = v.project([2.0, 0.0, 0.0]).unwrap();
    assert!(north[1] < 0.5);
}

#[test]
fn yaw_turns_the_view() {
    let east = Pose {
        yaw: FRAC_PI_2,
        ..level()
    };
    let p = view(fixed(0.0), &east).project([0.0, 10.0, -10.0]).unwrap();
    assert!((p[0] - 0.5).abs() < 1e-9);
    // An earth-frame gimbal ignores the vehicle yaw.
    let north = CameraPose {
        gimbal: true,
        stabilised: true,
        yaw_frame: YawFrame::Earth,
        ..fixed(0.0)
    };
    let p = view(north, &east).project([10.0, 0.0, -10.0]).unwrap();
    assert!((p[0] - 0.5).abs() < 1e-9);
}

/// The world point and the pixels every consumer of a camera pose agrees on.
#[test]
fn the_known_point_lands_on_the_known_pixel() {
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
    }
    let k: Known = serde_json::from_str(include_str!(
        "../../../ados-protocol/tests/fixtures/camera_pose_known_point.json"
    ))
    .unwrap();
    for c in k.cases {
        let [roll, pitch, yaw] = c.attitude;
        let vehicle = Pose {
            ned: k.vehicle_ned,
            roll,
            pitch,
            yaw,
        };
        let cam = Camera {
            w: k.frame[0],
            h: k.frame[1],
            pose: c.pose,
        };
        let p = View::new(&cam, &vehicle)
            .unwrap()
            .project(k.point_ned)
            .unwrap();
        assert!(near(p, c.image, 1e-4), "{}: {p:?}", c.name);
    }
}

#[test]
fn a_camera_with_no_usable_pose_has_no_view() {
    let cam = Camera {
        w: 1280.0,
        h: 720.0,
        pose: CameraPose {
            calibrated: false,
            ..fixed(0.0)
        },
    };
    assert!(View::new(&cam, &level()).is_none());
}

#[test]
fn segments_clip_at_the_near_plane() {
    let v = view(fixed(0.0), &level());
    let s = v.segment([-5.0, 1.0, -10.0], [10.0, 1.0, -10.0]).unwrap();
    assert!(s[0][0] > 0.5 && s[1][0] > 0.5);
    assert!(v.segment([-5.0, 0.0, -10.0], [-1.0, 0.0, -10.0]).is_none());
}

#[test]
fn screen_angle_is_clockwise_from_plus_x() {
    let down = View::screen_angle(CamPoint {
        x: -1.0,
        y: 0.0,
        z: 1.0,
    });
    assert!((down - FRAC_PI_2).abs() < 1e-9);
}
