#![allow(deprecated)]

use super::*;
use ados_config::camera_optics::camera_optics;
use ados_protocol::mavlink::ardupilotmega::{
    GimbalDeviceFlags, CAMERA_FOV_STATUS_DATA, GIMBAL_DEVICE_ATTITUDE_STATUS_DATA,
    MOUNT_ORIENTATION_DATA, NAMED_VALUE_FLOAT_DATA,
};

const MS: u64 = 1_000_000;
const T0: u64 = 10_000 * MS;
const CAMERA: u8 = 100;
const POD: u8 = 154;

fn resolver(yaml: &str) -> Resolver {
    let mut r = Resolver::default();
    r.set_cameras(camera_optics(yaml));
    r
}

/// A primary camera and a fixed belly one, both calibrated.
fn two_cameras() -> Resolver {
    resolver(
        "cameras:\n  - { id: main, role: primary, fov_deg: 80, mount_pitch_deg: -10 }\n  - { id: belly, fov_deg: 70, mount_pitch_deg: -90 }\n",
    )
}

fn pose(r: &Resolver, id: &str, now_ns: u64) -> CameraPose {
    r.poses(now_ns)
        .cameras
        .into_iter()
        .find(|c| c.camera_id == id)
        .unwrap()
}

/// `GIMBAL_DEVICE_ATTITUDE_STATUS` at `pitch` and `yaw` degrees.
fn attitude(pitch: f32, yaw: f32, earth: bool) -> MavMessage {
    let (sp, cp) = (pitch.to_radians() / 2.0).sin_cos();
    let (sy, cy) = (yaw.to_radians() / 2.0).sin_cos();
    MavMessage::GIMBAL_DEVICE_ATTITUDE_STATUS(GIMBAL_DEVICE_ATTITUDE_STATUS_DATA {
        q: [cp * cy, -sp * sy, sp * cy, cp * sy],
        flags: GimbalDeviceFlags::from_bits_truncate(if earth { 64 } else { 32 }),
        ..GIMBAL_DEVICE_ATTITUDE_STATUS_DATA::default()
    })
}

fn zoom_factor(name: &str, value: f32) -> MavMessage {
    MavMessage::NAMED_VALUE_FLOAT(NAMED_VALUE_FLOAT_DATA {
        value,
        name: name.into(),
        ..NAMED_VALUE_FLOAT_DATA::default()
    })
}

fn fov_status(hfov: f32) -> MavMessage {
    MavMessage::CAMERA_FOV_STATUS(CAMERA_FOV_STATUS_DATA {
        hfov,
        ..CAMERA_FOV_STATUS_DATA::default()
    })
}

fn close(a: Option<f32>, b: f32) -> bool {
    a.is_some_and(|a| (a - b).abs() < 0.01)
}

#[test]
fn a_fixed_camera_looks_along_its_mount() {
    let r = two_cameras();
    let p = pose(&r, "main", T0);
    assert!(p.usable() && !p.gimbal && !p.stabilised);
    assert_eq!(
        (p.pitch_deg, p.yaw_deg, p.hfov_deg, p.zoom),
        (Some(-10.0), Some(0.0), Some(80.0), Some(1.0))
    );
    assert_eq!(p.stamp_ns, T0);
}

#[test]
fn a_camera_missing_a_value_is_not_calibrated_whatever_the_gimbal_says() {
    for yaml in [
        "",
        "cameras:\n  - { id: main, fov_deg: 80 }\n",
        "cameras:\n  - { id: main, mount_pitch_deg: -10 }\n",
    ] {
        let mut r = resolver(yaml);
        assert!(!pose(&r, "main", T0).usable(), "{yaml:?}");
        r.on_message(T0, AUTOPILOT, &attitude(-30.0, 0.0, false));
        let p = pose(&r, "main", T0);
        assert!(!p.calibrated && !p.usable(), "{yaml:?}");
    }
}

#[test]
fn the_gimbal_turns_the_primary_camera_only() {
    let mut r = two_cameras();
    assert!(r.on_message(T0, AUTOPILOT, &attitude(-35.0, 50.0, true)));
    let p = pose(&r, "main", T0 + 20 * MS);
    assert!(p.usable() && p.gimbal && p.stabilised);
    assert_eq!(p.yaw_frame, YawFrame::Earth);
    assert!(close(p.pitch_deg, -35.0) && close(p.yaw_deg, 50.0), "{p:?}");
    assert_eq!(p.stamp_ns, T0, "stamped when the attitude arrived");
    let belly = pose(&r, "belly", T0 + 20 * MS);
    assert!(!belly.gimbal && belly.pitch_deg == Some(-90.0));

    assert!(r.on_message(T0 + 100 * MS, AUTOPILOT, &attitude(-35.0, 20.0, false)));
    assert_eq!(pose(&r, "main", T0 + 100 * MS).yaw_frame, YawFrame::Vehicle);
}

#[test]
fn a_silent_gimbal_points_nowhere_known() {
    let mut r = two_cameras();
    r.on_message(T0, AUTOPILOT, &attitude(-35.0, 0.0, false));
    let now = T0 + GIMBAL_SILENT_NS + MS;
    let p = pose(&r, "main", now);
    assert!(p.gimbal && p.calibrated && !p.usable());
    assert_eq!(
        (p.pitch_deg, p.yaw_deg),
        (None, None),
        "not the mount pitch"
    );
    assert_eq!(p.stamp_ns, now);
    r.on_message(now, AUTOPILOT, &attitude(-20.0, 0.0, false));
    assert!(pose(&r, "main", now).usable());
}

#[test]
fn a_pods_own_attitude_stands_in_for_a_flight_controller_without_one() {
    let mut r = two_cameras();
    assert!(r.on_message(T0, POD, &attitude(-50.0, 5.0, false)));
    assert!(close(pose(&r, "main", T0).pitch_deg, -50.0));
    // The flight controller's wins while it reports, over the older message too.
    assert!(r.on_message(T0 + 50 * MS, AUTOPILOT, &attitude(-40.0, 5.0, false)));
    assert!(!r.on_message(T0 + 100 * MS, POD, &attitude(-50.0, 5.0, false)));
    let mount = MavMessage::MOUNT_ORIENTATION(MOUNT_ORIENTATION_DATA {
        pitch: -5.0,
        ..MOUNT_ORIENTATION_DATA::default()
    });
    assert!(!r.on_message(T0 + 100 * MS, AUTOPILOT, &mount));
    assert!(close(pose(&r, "main", T0 + 100 * MS).pitch_deg, -40.0));
    // Once it has fallen silent the pod is heard again.
    let later = T0 + 50 * MS + GIMBAL_SILENT_NS + MS;
    assert!(r.on_message(later, POD, &attitude(-50.0, 5.0, false)));
    assert!(close(pose(&r, "main", later).pitch_deg, -50.0));
    // Another component's attitude is nobody's gimbal.
    assert!(!r.on_message(later, 190, &attitude(0.0, 0.0, false)));
}

#[test]
fn zoom_narrows_the_field_of_view_by_the_tangent() {
    let half = |deg: f32| (deg.to_radians() / 2.0).tan();
    let mut r = two_cameras();
    assert!(r.on_message(T0, CAMERA, &zoom_factor("ZOOM", 2.0)));
    let p = pose(&r, "main", T0);
    assert_eq!(p.zoom, Some(2.0));
    let hfov = p.hfov_deg.unwrap();
    assert!((half(hfov) - half(80.0) / 2.0).abs() < 1e-5, "{hfov}");
    assert_eq!(pose(&r, "belly", T0).zoom, Some(1.0));

    // The field of view itself, from a camera that reports that instead.
    assert!(r.on_message(T0, CAMERA, &fov_status(hfov)));
    let p = pose(&r, "main", T0);
    assert_eq!(p.hfov_deg, Some(hfov));
    assert!(close(p.zoom, 2.0), "{p:?}");

    // Silent, it is unknown, not wide again.
    let p = pose(&r, "main", T0 + ZOOM_SILENT_NS + MS);
    assert!(p.zoom.is_none() && p.hfov_deg.is_none() && !p.usable());
}

#[test]
fn only_a_cameras_own_sane_report_is_a_zoom() {
    let mut r = two_cameras();
    assert!(
        !r.on_message(T0, AUTOPILOT, &fov_status(30.0)),
        "a parameter"
    );
    assert!(!r.on_message(T0, CAMERA, &zoom_factor("ZOOMS", 2.0)));
    for bad in [0.0, 0.5, f32::NAN, f32::INFINITY] {
        assert!(
            !r.on_message(T0, CAMERA, &zoom_factor("ZOOM", bad)),
            "{bad}"
        );
    }
    for bad in [0.0, 180.0, f32::NAN] {
        assert!(!r.on_message(T0, CAMERA, &fov_status(bad)), "{bad}");
    }
    assert_eq!(pose(&r, "main", T0).hfov_deg, Some(80.0));
}
