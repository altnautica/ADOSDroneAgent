use super::facts::Fc;
use super::*;
use crate::routes::peripherals::usb::parse_lsusb;

fn ids(subject: Subject) -> Vec<String> {
    let rows = rows(&Facts::nothing(), subject);
    rows.into_iter().map(|i| i.id).collect()
}

#[test]
fn each_profile_checks_what_it_is_made_of() {
    assert_eq!(
        ids(Subject::new("drone", "direct")).join(" "),
        "board fc camera uplink radio_wfb radio_4g gps"
    );
    assert_eq!(
        ids(Subject::new("ground-station", "direct")).join(" "),
        "board radio_wfb mesh_dongle oled display buttons hdmi joystick uplink"
    );
    assert_eq!(
        ids(Subject::new("visor", "")).join(" "),
        "board fc camera gps oled display buttons uplink"
    );
    // A profile with no sweep of its own is swept as a drone.
    assert_eq!(Subject::new("workstation", ""), Subject::new("drone", ""));
}

#[test]
fn a_second_radio_is_required_only_for_a_mesh_role() {
    let mut facts = Facts::nothing();
    facts.radios = parse_lsusb("Bus 001 Device 002: ID 0bda:b812 Realtek\n");
    let dongle = |facts: &Facts, role: &str| {
        let rows = rows(facts, Subject::new("ground_station", role));
        let row = rows.into_iter().find(|i| i.id == "mesh_dongle").unwrap();
        (row.required, row.state)
    };
    assert_eq!(dongle(&facts, "direct"), (false, HardwareState::Warning));
    assert_eq!(dongle(&facts, "relay"), (true, HardwareState::Missing));
    facts.radios.extend(facts.radios.clone());
    assert_eq!(dongle(&facts, "receiver"), (true, HardwareState::Ok));
}

#[test]
fn a_reachable_msp_controller_is_a_healthy_one() {
    let mut facts = Facts::nothing();
    facts.fc = Fc {
        reachable: true,
        variant: Some("betaflight".into()),
        port: Some("/dev/ttyACM0".into()),
        baud: Some(115200),
        ..Fc::default()
    };
    let item = items::flight_controller(&facts);
    assert_eq!(item.state, HardwareState::Ok);
    assert_eq!(item.label, "Flight controller · Betaflight (MSP)");
    assert_eq!(item.detail, "MSP on /dev/ttyACM0 @ 115200 baud");
}

#[test]
fn a_silent_serial_device_is_not_a_missing_controller() {
    let mut facts = Facts::nothing();
    let missing = items::flight_controller(&facts);
    assert_eq!(missing.state, HardwareState::Missing);
    assert!(missing.required);
    facts.fc_serial = true;
    let silent = items::flight_controller(&facts);
    assert_eq!(silent.state, HardwareState::Warning);
    // The controller may run any firmware.
    assert!(!silent.detail.contains("MAVLink"));
}

fn check(items: Vec<HardwareCheckItem>) -> HardwareCheckStatus {
    HardwareCheckStatus {
        profile: "ground_station".into(),
        ground_role: "relay".into(),
        items,
        last_run: now_iso(),
    }
}

#[test]
fn the_step_completes_with_the_required_components() {
    let item = |required, state| HardwareCheckItem {
        required,
        state,
        ..HardwareCheckItem::default()
    };
    let (state, _) = step(&check(vec![item(false, HardwareState::Missing)]));
    assert_eq!(state, SetupStepState::Complete);
    let mut items = vec![
        item(true, HardwareState::Ok),
        item(true, HardwareState::Missing),
    ];
    let (state, detail) = step(&check(items.clone()));
    assert_eq!(state, SetupStepState::NeedsAction);
    assert_eq!(detail, "1 of 2 required components detected.");
    items[1].state = HardwareState::Ok;
    assert_eq!(step(&check(items)).0, SetupStepState::Complete);
}

#[test]
fn a_stored_sweep_serves_its_own_profile_while_it_is_recent() {
    let dir = tempfile::tempdir().unwrap();
    assert!(read(dir.path()).is_none());
    let mut stored = check(Vec::new());
    write(dir.path(), &stored).unwrap();
    assert_eq!(read(dir.path()), Some(stored.clone()));
    assert!(is_recent(&stored));
    assert!(is_of(&stored, Subject::new("ground_station", "relay")));
    assert!(!is_of(&stored, Subject::new("ground_station", "direct")));
    assert!(!is_of(&stored, Subject::new("drone", "relay")));
    for stale in ["2020-01-01T00:00:00+05:30", "2999-01-01T00:00:00Z", "", "x"] {
        stored.last_run = stale.into();
        assert!(!is_recent(&stored), "{stale:?}");
    }
    std::fs::write(stored_at(dir.path()), "{").unwrap();
    assert!(read(dir.path()).is_none());
}
