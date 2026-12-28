//! A fleet over a Wi-Fi router.

use serde_json::{json, Value};

use super::{app_on, fleet, keys, row_of, toasts};
use crate::overlay::Overlay;
use crate::showcase::fleet_doc;
use crate::ui::tests::draw;

#[test]
fn the_router_line_and_its_drones_fit_80_by_24() {
    let mut app = app_on(1);
    fleet(&mut app, fleet_doc::router_members());
    let text = draw(&mut app, 80, 24);
    let line = "Router      Field  192.168.50.10  drones per AP  01:01 5  01:02 4 less quality";
    assert!(text.contains(line), "{text}");
    assert!(!text.contains("No hotspot"), "{text}");
    let row = row_of(&text, "ados-0001");
    assert!(row.contains("Router") && !row.contains("Wi-Fi"), "{row}");
}

#[test]
fn a_router_drones_cannot_use_says_why_in_place_of_its_address() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::router_members();
    doc["router"]["addr"] = Value::Null;
    doc["router"]["problem"] = json!("No wired port has an address from the router.");
    fleet(&mut app, doc);
    let text = draw(&mut app, 80, 24);
    let line = "Router      Field  No wired port has an address from the router.";
    assert!(text.contains(line), "{text}");
}

#[test]
fn a_drone_on_the_router_is_never_offered_a_hotspot() {
    let mut app = app_on(1);
    let mut doc = fleet_doc::router_members();
    doc["hotspots"] = fleet_doc::members(1)["hotspots"].clone();
    doc["members"][1]["via_router"] = json!(false);
    fleet(&mut app, doc.clone());
    assert!(!draw(&mut app, 160, 50).contains("m move"));
    keys(&mut app, "m");
    assert!(app.core.overlays.is_empty());
    assert_eq!(
        toasts(&app),
        ["No other radio group is up, and a router drone takes no hotspot"]
    );
    // The next drone is on a hotspot.
    keys(&mut app, "j");
    assert!(draw(&mut app, 160, 50).contains("m move"));

    doc["radio_groups"] = json!([fleet_doc::radio_groups()[0]]);
    fleet(&mut app, doc);
    keys(&mut app, "k");
    assert!(draw(&mut app, 160, 50).contains("m move"));
    keys(&mut app, "m");
    let Some(Overlay::Picker(p)) = app.core.overlays.last() else {
        panic!("expected the move question");
    };
    assert_eq!(p.items, ["RTL g1, channel 149"]);
}
