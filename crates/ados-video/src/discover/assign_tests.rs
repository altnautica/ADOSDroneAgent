use super::*;

fn camera(kind: &str, path: &str, role: &str) -> DiscoveredCamera {
    DiscoveredCamera {
        name: format!("{kind} {path}"),
        camera_type: kind.to_string(),
        device_path: path.to_string(),
        hardware_role: role.to_string(),
        ..Default::default()
    }
}

/// A probe that found a CSI camera on `/dev/video0` (its pick) and USB
/// cameras on `/dev/video2` and `/dev/video4`, plus a codec node.
fn probe() -> DiscoveryResult {
    DiscoveryResult {
        cameras: vec![
            camera("usb", "/dev/video11", "codec"),
            camera("csi", "/dev/video0", "camera"),
            camera("usb", "/dev/video2", "camera"),
            camera("usb", "/dev/video4", "camera"),
        ],
        primary: Some(Primary {
            device_path: "/dev/video0".into(),
            name: "csi /dev/video0".into(),
        }),
        total_cameras: 4,
    }
}

fn primary_path(r: &DiscoveryResult) -> Option<&str> {
    r.primary.as_ref().map(|p| p.device_path.as_str())
}

#[test]
fn the_configured_device_wins_over_the_probe_pick() {
    // cameras: [{id: eo, role: primary, source: /dev/video2},
    //           {id: nav, source: /dev/video0, capture: true}]
    let mut r = probe();
    r.assign_primary("/dev/video2", &["/dev/video0"], true);
    assert_eq!(primary_path(&r), Some("/dev/video2"));
    assert_eq!(r.primary.as_ref().unwrap().name, "usb /dev/video2");
}

#[test]
fn a_device_of_another_leg_is_never_the_primary() {
    // A hint source: the probe's pick is taken, so the next ranked camera.
    let mut r = probe();
    r.assign_primary("csi", &["/dev/video0"], true);
    assert_eq!(primary_path(&r), Some("/dev/video2"));
    // A configured device another leg has is not honoured, nor replaced.
    let mut r = probe();
    r.assign_primary("/dev/video0", &["/dev/video0", "/dev/video2"], true);
    assert_eq!(primary_path(&r), None);
    // Every real camera taken: no primary, never the codec node.
    let mut r = probe();
    r.assign_primary("csi", &["/dev/video0", "/dev/video2", "/dev/video4"], true);
    assert_eq!(primary_path(&r), None);
}

#[test]
fn a_declared_primary_that_is_absent_is_never_substituted() {
    // The front camera dropped off; the belly camera and a spare are present.
    let mut r = probe();
    r.assign_primary("/dev/video8", &["/dev/video2"], true);
    assert_eq!(primary_path(&r), None);
    // The cameras found are still listed for the other legs.
    assert_eq!(r.cameras.len(), 4);
}

#[test]
fn an_indexed_ribbon_source_names_that_camera_alone() {
    let mut r = probe();
    r.cameras.push(camera("csi", "/dev/video1", "camera"));
    r.assign_primary("csi:1", &[], true);
    assert_eq!(primary_path(&r), Some("/dev/video1"));
    // The USB camera on `/dev/video2` is not ribbon camera 2.
    let mut r = probe();
    r.assign_primary("csi:2", &[], true);
    assert_eq!(primary_path(&r), None);
    // Another leg's ribbon camera is not taken for a hint.
    let mut r = probe();
    r.assign_primary("csi", &["csi:0"], true);
    assert_eq!(primary_path(&r), Some("/dev/video2"));
}

#[test]
fn without_a_roster_the_probe_pick_stands() {
    let mut r = probe();
    r.assign_primary("csi", &[], false);
    assert_eq!(primary_path(&r), Some("/dev/video0"));
    // A single-camera node whose device was renamed keeps its picture.
    let mut r = probe();
    r.assign_primary("/dev/video8", &[], false);
    assert_eq!(primary_path(&r), Some("/dev/video0"));
    // An empty probe has nothing to assign.
    let mut r = DiscoveryResult::empty();
    r.assign_primary("/dev/video2", &[], false);
    assert_eq!(primary_path(&r), None);
}
