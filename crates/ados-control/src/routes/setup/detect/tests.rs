use super::*;

use DetectSource::{Default as Untold, Detected, Tiebreaker};
use WizardProfile::{Drone, GroundStation, Visor};

fn pick(found: Found, recorded: Option<WizardProfile>) -> (WizardProfile, DetectSource) {
    let d = decide(&found, recorded);
    (d.profile, d.source)
}

#[test]
fn the_side_with_more_evidence_wins() {
    let air = Found {
        fc_port: Some(FcPort::Other),
        radio: true,
        ..Found::default()
    };
    assert_eq!(pick(air, None), (Drone, Detected));
    let ground = Found {
        oled: true,
        radio: true,
        uplink: true,
        ..Found::default()
    };
    assert_eq!(pick(ground, Some(Drone)), (GroundStation, Detected));
}

#[test]
fn a_tie_falls_to_the_recorded_profile_then_to_drone() {
    // A radio alone says as much for one side as for the other.
    let radio = Found {
        radio: true,
        ..Found::default()
    };
    assert_eq!(
        pick(radio.clone(), Some(GroundStation)),
        (GroundStation, Tiebreaker)
    );
    assert_eq!(pick(radio.clone(), None), (Drone, Untold));
    // A recorded profile that is not among the leaders does not count.
    assert_eq!(pick(radio, Some(Visor)), (Drone, Untold));
}

#[test]
fn a_real_flight_controller_outweighs_an_old_hostname() {
    let found = Found {
        fc_port: Some(FcPort::Autopilot),
        radio: true,
        uplink: true,
        hostname: "gs-field".into(),
        ..Found::default()
    };
    assert_eq!(pick(found, None).0, Drone);
    let bare = Found {
        radio: true,
        hostname: "GS-field".into(),
        ..Found::default()
    };
    assert_eq!(pick(bare, None), (GroundStation, Detected));
}

#[test]
fn declared_buttons_are_reported_but_earn_nothing() {
    let found = Found {
        buttons: true,
        ..Found::default()
    };
    let d = decide(&found, None);
    assert_eq!((d.air_score, d.ground_score, d.visor_score), (0, 0, 0));
    assert!(d.signals["buttons_gpio"]);
    assert_eq!(d.signals.len(), 8);
}

#[test]
fn the_sensor_hub_makes_a_visor_whatever_else_is_attached() {
    let found = Found {
        hub: Some(Hub::Firmware),
        fc_port: Some(FcPort::Autopilot),
        fc_link: true,
        radio: true,
        gnss: true,
        ..Found::default()
    };
    let d = decide(&found, Some(Drone));
    assert_eq!((d.profile, d.source), (Visor, Detected));
    // Its own link is not counted for an aircraft: the radio and the fix are.
    assert_eq!(d.air_score, 3);
    assert_eq!(d.visor_score, 4);
}

#[test]
fn an_autopilot_with_cameras_is_a_visor_only_without_a_radio() {
    let found = |radio| Found {
        hub: Some(Hub::AutopilotWithCameras),
        fc_port: Some(FcPort::Autopilot),
        radio,
        ..Found::default()
    };
    assert_eq!(pick(found(false), None).0, Visor);
    assert_eq!(pick(found(true), None).0, Drone);
}

#[test]
fn a_fix_beside_an_oled_is_no_evidence_of_an_aircraft() {
    let found = |oled| Found {
        gnss: true,
        oled,
        ..Found::default()
    };
    assert_eq!(decide(&found(false), None).air_score, 2);
    let with_panel = decide(&found(true), None);
    assert_eq!(with_panel.air_score, 0);
    assert!(with_panel.signals["gps_serial"]);
}

#[test]
fn hostnames_carry_a_hint_only_by_known_prefixes() {
    assert_eq!(suggested_by_hostname(" GCS-1 "), Some(GroundStation));
    assert_eq!(suggested_by_hostname("skynode"), Some(Drone));
    assert_eq!(suggested_by_hostname("visor-2"), Some(Visor));
    assert_eq!(suggested_by_hostname("raspberrypi"), None);
    assert_eq!(suggested_by_hostname(""), None);
}

#[test]
fn a_stored_detection_reads_back_and_a_damaged_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(stored(dir.path()), None);
    let detection = decide(&Found::default(), None);
    write_json_atomic(&snapshot_path(dir.path()), &detection, 0o644).unwrap();
    assert_eq!(stored(dir.path()), Some(detection));
    std::fs::write(snapshot_path(dir.path()), "{}").unwrap();
    assert_eq!(stored(dir.path()), None);
}
