use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{json, Value};

use crate::app::{App, Core, Slot, TabId};
use crate::args::Target;
use crate::model::ProfileRoutes;
use crate::overlay::Overlay;
use crate::poll::ResourceId;
use crate::prefs::PrefsStore;
use crate::showcase::fleet_doc;
use crate::ui::tests::{draw, feed};

mod requests;
mod router;

fn status(profile: &str) -> Value {
    json!({
        "version": "0.99.108", "device_name": "ados-gs", "profile": profile,
        "paired": true, "mavlink": {"connected": false}
    })
}

/// A ground station on `port` with the Fleet tab open.
fn app_on(port: u16) -> App {
    let target = Target::from_host(None, "127.0.0.1", port);
    let latest = Arc::new(Mutex::new(None));
    let mut app = App::new(Core::new(target, None, PrefsStore::load(None), latest));
    let routes = ProfileRoutes::default();
    feed(&mut app, status("ground_station"), routes, Duration::ZERO);
    app.on_key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE));
    assert_eq!(app.core.tab, TabId::Fleet);
    app
}

fn land(app: &mut App, id: ResourceId, value: Value) {
    let slot = Slot {
        value: Some(value),
        error: None,
        code: None,
        error_body: None,
        at: Instant::now(),
    };
    app.core.res.insert(id.clone(), slot);
    app.tabs
        .get_mut(TabId::Fleet, "ground_station")
        .on_resource(&mut app.core, &id);
}

fn fleet(app: &mut App, doc: Value) {
    land(app, ResourceId::FleetMembers, doc);
}

fn keys(app: &mut App, text: &str) {
    for c in text.chars() {
        let code = if c == '\n' {
            KeyCode::Enter
        } else {
            KeyCode::Char(c)
        };
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
}

fn toasts(app: &App) -> Vec<String> {
    app.core.toasts.history().map(|t| t.text.clone()).collect()
}

/// The table row of the drone called `name`.
fn row_of(text: &str, name: &str) -> String {
    text.lines()
        .filter(|l| l.starts_with('│') && !l.contains("Station controls"))
        .find(|l| l.contains(name))
        .unwrap_or_else(|| panic!("no row for {name}\n{text}"))
        .to_string()
}

#[test]
fn a_full_fleet_fits_80_by_24_and_scrolls_to_its_last_drone() {
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::members(24));
    land(&mut app, ResourceId::FleetInvite, fleet_doc::invite());
    let text = draw(&mut app, 80, 24);
    for want in [
        "Drones 24  Wi-Fi 22  RTL 0  offline 2  focus 1/4  join file 5/24, 23h 41m left",
        "Hotspot A   ch 36   80 MHz  11/13 drones  busy  31%",
        "Hotspot B   ch 149  80 MHz",
        "Station controls  ★ ados-0003",
        "# Name          Armed Batt Link     dBm Mbps Loss Tier   Video Boxes Seen",
        "1/24",
    ] {
        assert!(text.contains(want), "missing {want:?}\n{text}");
    }
    let focused = row_of(&text, "ados-0002");
    assert!(
        focused.contains("main") && focused.contains("3950"),
        "{focused}"
    );
    let flown = row_of(&text, "ados-0003");
    assert!(
        flown.contains("★03") && flown.contains("ARMED") && flown.contains("88%"),
        "{flown}"
    );
    assert_eq!(text.matches('★').count(), 2, "one row is marked\n{text}");
    assert!(row_of(&text, "ados-0005").contains("low*"), "{text}");
    assert!(!text.contains("ados-0024"), "{text}");

    keys(&mut app, "G");
    let text = draw(&mut app, 80, 24);
    assert!(text.contains("24/24"), "{text}");
    assert!(row_of(&text, "ados-0024").contains("offline"), "{text}");
    assert!(text.contains("Hotspot A"), "the radios stay\n{text}");
    assert!(!text.contains("ados-0001"), "{text}");
}

#[test]
fn a_large_screen_shows_every_drone_with_units() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::members(24);
    doc["radio_groups"] = fleet_doc::radio_groups();
    fleet(&mut app, doc);
    let text = draw(&mut app, 160, 50);
    for slot in 1..=24 {
        row_of(&text, &format!("ados-{slot:04}"));
    }
    for want in [
        "Signal dBm Speed Mbps Loss Tier        Video kbps Boxes Hz Last seen",
        "low fixed",
        "RTL g1      ch 149",
        "r5 down",
    ] {
        assert!(text.contains(want), "missing {want:?}\n{text}");
    }
}

#[test]
fn many_radios_never_push_the_table_off_a_small_screen() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::members(24);
    let group = fleet_doc::radio_groups()[0].clone();
    doc["radio_groups"] = json!(vec![group; 20]);
    fleet(&mut app, doc);
    let text = draw(&mut app, 80, 24);
    assert!(text.contains("more lines"), "{text}");
    row_of(&text, "ados-0006");
}

#[test]
fn what_could_not_be_read_is_a_dash_and_never_a_zero() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::members(24);
    doc["members"][23]["last_seen_ms"] = Value::Null;
    doc["members"][23]["tier"] = Value::Null;
    doc["hotspots"][0]["stations"] = Value::Null;
    doc["hotspots"][0]["busy_pct"] = Value::Null;
    fleet(&mut app, doc);
    keys(&mut app, "G");
    let text = draw(&mut app, 80, 24);
    let row = row_of(&text, "ados-0024");
    let (_, readings) = row.split_once("ados-0024").unwrap();
    // Armed, battery, signal, speed, loss, tier, video, boxes and last seen.
    assert_eq!(readings.matches('—').count(), 9, "{row}");
    assert!(!readings.contains('0'), "{row}");
    assert!(text.contains("—/13 drones  busy    —"), "{text}");
}

#[test]
fn with_no_drone_chosen_the_page_says_the_controls_are_on_none() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::members(24);
    doc["selected"] = Value::Null;
    fleet(&mut app, doc);
    let text = draw(&mut app, 80, 24);
    assert!(text.contains("Station controls  on no drone"), "{text}");
    assert!(!text.contains('★'), "{text}");
}

#[test]
fn a_hotspot_that_is_down_says_why_and_old_readings_say_so() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::members(4);
    doc["hotspots"][1]["up"] = json!(false);
    doc["hotspots"][1]["error"] = json!("its dongle was unplugged");
    fleet(&mut app, doc);
    let text = draw(&mut app, 80, 24);
    assert!(text.contains("down: its dongle was unplugged"), "{text}");
    assert!(!text.contains("readings are old"), "{text}");

    let slot = app.core.res.get_mut(&ResourceId::FleetMembers).unwrap();
    slot.error = Some("Cannot reach the agent".into());
    let text = draw(&mut app, 80, 24);
    assert!(
        text.contains("These readings are old: Cannot reach the agent"),
        "{text}"
    );
}

#[test]
fn an_empty_fleet_says_how_to_add_a_drone() {
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::members(0));
    assert!(draw(&mut app, 80, 24).contains("Press i to make a join file"));
    // Nothing to act on.
    keys(&mut app, "x");
    assert!(app.core.overlays.is_empty());
}

#[test]
fn the_page_is_absent_on_a_drone() {
    let mut app = crate::ui::tests::test_app();
    let routes = ProfileRoutes::default();
    feed(&mut app, status("drone"), routes, Duration::ZERO);
    keys(&mut app, "0");
    assert_eq!(app.core.tab, TabId::Overview);
    assert_eq!(toasts(&app), ["Not available on a drone"]);
}

#[test]
fn help_lists_the_fleet_keys_and_how_to_close() {
    let mut app = app_on(1);
    keys(&mut app, "?");
    let text = draw(&mut app, 80, 24);
    assert!(text.contains("Esc close"), "{text}");
    assert!(text.contains("Rename the drone"), "{text}");
}

#[test]
fn an_armed_drone_is_neither_moved_restarted_nor_removed() {
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::members(24));
    keys(&mut app, "jjmvx");
    assert!(app.core.overlays.is_empty());
    assert_eq!(
        toasts(&app),
        [
            "ados-0003 is armed: disarm it before moving it",
            "ados-0003 is armed: disarm it before restarting its video",
            "ados-0003 is armed: disarm it before removing it",
        ]
    );
}

#[test]
fn an_unknown_arm_state_is_named_in_the_question() {
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::members(24));
    keys(&mut app, "Gx");
    let Some(Overlay::Confirm(c)) = app.core.overlays.last() else {
        panic!("expected the remove question");
    };
    assert!(c.body[1].contains("arm state is unknown"), "{:?}", c.body);
}
