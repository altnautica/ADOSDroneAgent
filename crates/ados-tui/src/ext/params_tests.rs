//! Tests for plugin parameters as settings rows.

use super::*;
use serde_json::json;

fn detail() -> Value {
    json!({"manifest": {"gcs": {"contributes": {
        "parameters": [
            {"key": "detector", "schema": {"type": "string"}, "binding": "engine.detector",
             "ui": {"widget": "model"}},
            {"key": "mode", "schema": {"type": "string", "enum": ["auto", "manual"], "default": "auto"},
             "ui": {"label": "p.mode", "group": "tracking", "order": 2,
                    "options": [{"value": "auto", "label": "p.auto"}, {"value": "manual", "label": "By hand"}]}},
            {"key": "gain", "schema": {"type": "number", "minimum": 0.5, "maximum": 4, "default": 1},
             "ui": {"label": "Gain", "group": "tracking", "order": 1, "help": "Loop gain",
                    "visible_if": {"all": [{"key": "mode", "in": ["manual"]}, {"key": "distance_m", "min": 5}]}}},
            {"key": "tilt", "schema": {"type": "number"},
             "ui": {"group": "tracking", "unit": "deg", "unset": "What the camera reports"}},
            {"key": "relay", "schema": {"type": "boolean", "default": false}, "ui": {"group": "ground"}},
        ],
        "settings": [
            {"id": "ground", "title": "Relay", "order": 1, "profile": ["ground-station"]},
            {"id": "tracking", "title": "s.tracking", "order": 20},
            {"id": "follow", "title": "Follow", "order": 10, "parameters": [
                {"key": "distance_m", "schema": {"type": "integer", "minimum": 3, "maximum": 30, "default": 8},
                 "ui": {"unit": "m"}},
                {"key": "active", "schema": {"type": "boolean", "default": false},
                 "ui": {"enabled_if": {"key": "mode", "not": "auto"}, "disabled_reason": "Pick a mode first",
                        "confirm": "The drone moves."}}
            ]}
        ]
    }}}})
}

fn values(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn rows(items: &[Item]) -> Vec<&EditRow> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Row(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn headers(items: &[Item]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Header(h) => Some(h.as_str()),
            _ => None,
        })
        .collect()
}

fn find(items: &[Item], key: &str) -> EditRow {
    rows(items)
        .into_iter()
        .find(|r| r.key == key)
        .unwrap()
        .clone()
}

#[test]
fn rows_stand_under_their_sections_titles_in_section_order() {
    let locale =
        values(json!({"s.tracking": "Tracking", "p.mode": "Track mode", "p.auto": "Automatic"}));
    let on_drone = items(&defs(&detail(), "drone"), &Map::new(), Some(&locale));
    assert_eq!(headers(&on_drone), ["Follow", "Tracking"]);
    // The unsectioned detector comes last, without a heading of its own.
    assert_eq!(rows(&on_drone).last().unwrap().key, "detector");
    let on_ground = items(
        &defs(&detail(), "ground_station"),
        &Map::new(),
        Some(&locale),
    );
    assert_eq!(headers(&on_ground), ["Relay", "Follow", "Tracking"]);
}

#[test]
fn values_show_the_choices_words_and_the_unit() {
    let locale = values(json!({"p.mode": "Track mode", "p.auto": "Automatic"}));
    let it = items(
        &defs(&detail(), "drone"),
        &values(json!({"distance_m": 12})),
        Some(&locale),
    );
    let mode = find(&it, "mode");
    assert_eq!(mode.label, "Track mode");
    assert_eq!(mode.shown(mode.value.as_ref(), false), "Automatic");
    assert_eq!(mode.shown(Some(&json!("manual")), false), "By hand");
    let distance = find(&it, "distance_m");
    assert_eq!(distance.label, "Distance m");
    assert_eq!(distance.shown(distance.value.as_ref(), false), "12 m");
    assert!(distance.non_default());
    assert!(!distance.help.contains("Default"));
    assert!(mode.help.contains("nothing is stored"));
}

#[test]
fn a_setting_without_a_value_says_what_applies() {
    let it = items(&defs(&detail(), "drone"), &Map::new(), None);
    let tilt = find(&it, "tilt");
    assert_eq!(tilt.value, None);
    assert_eq!(tilt.help, "Not set: What the camera reports");
    assert_eq!(tilt.shown(None, false), "—");
}

#[test]
fn conditions_hide_a_row_or_lock_it_with_the_reason() {
    let d = defs(&detail(), "drone");
    let at_rest = items(&d, &Map::new(), None);
    assert!(rows(&at_rest).iter().all(|r| r.key != "gain"));
    let active = find(&at_rest, "active");
    assert!(active.read_only);
    assert!(active.help.contains("Pick a mode first"));
    assert!(active.help.contains("The drone moves."));

    let by_hand = items(&d, &values(json!({"mode": "manual"})), None);
    assert!(!find(&by_hand, "active").read_only);
    // Ordered by ui.order inside its section: gain (1) before mode (2).
    let keys: Vec<&str> = rows(&by_hand).iter().map(|r| r.key.as_str()).collect();
    assert_eq!(
        keys,
        ["distance_m", "active", "gain", "mode", "tilt", "detector"]
    );
    let close = items(
        &d,
        &values(json!({"mode": "manual", "distance_m": 4})),
        None,
    );
    assert!(rows(&close).iter().all(|r| r.key != "gain"));
}

#[test]
fn kinds_come_from_the_schema() {
    let d = defs(&detail(), "");
    let kind = |key: &str| d.iter().find(|p| p.key == key).unwrap().kind.clone();
    assert_eq!(
        kind("mode"),
        Kind::Enum(vec![json!("auto"), json!("manual")])
    );
    assert_eq!(
        kind("gain"),
        Kind::Num {
            min: Some(0.5),
            max: Some(4.0)
        }
    );
    assert_eq!(
        kind("distance_m"),
        Kind::Int {
            min: Some(3),
            max: Some(30)
        }
    );
    assert_eq!(kind("active"), Kind::Bool);
    let detector = d.iter().find(|p| p.key == "detector").unwrap();
    assert!(
        !detector.writable,
        "a detector-bound model picker is read-only"
    );
}
