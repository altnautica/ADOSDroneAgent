//! The fleet router on the Settings tab: shown, never edited.

use serde_json::{json, Value};

use super::{profile_app, put};
use crate::app::App;
use crate::keymap::Command;
use crate::poll::ResourceId;
use crate::ui::tests::draw;

/// The Hotspot page of a node with this profile, after `router` landed.
fn hotspot_page(profile: &str, router: Value) -> App {
    let mut app = profile_app(profile);
    app.tabs.settings.goto_page(&mut app.core, "hotspot");
    put(&mut app, ResourceId::FleetRouter, router);
    app
}

fn asks_for_the_router(app: &App) -> bool {
    let subs = crate::app::Tab::subs(&app.tabs.settings, &app.core);
    subs.iter().any(|s| s.id == ResourceId::FleetRouter)
}

#[test]
fn the_hotspot_page_of_a_ground_station_shows_its_fleet_router() {
    let mut view = json!({
        "enabled": true, "ssid": "Field", "addr": "192.168.50.11", "iface": "eno1",
        "interface": "", "passphrase_set": true, "ports": [], "problem": null,
        "warnings": ["This computer's address on the router changed from 192.168.50.10 to \
                      192.168.50.11. Reserve 192.168.50.10 for it in the router."]
    });
    let mut app = hotspot_page("ground_station", view.clone());
    assert!(asks_for_the_router(&app));
    let text = draw(&mut app, 80, 24);
    for want in [
        "Fleet router",
        "Wi-Fi name",
        "192.168.50.11",
        "changed from",
        "in the router.",
        "Set it up with: ados network router set",
    ] {
        assert!(text.contains(want), "missing {want:?}\n{text}");
    }

    view["addr"] = Value::Null;
    view["problem"] = json!("Several wired ports are connected. Choose the one the router is on.");
    put(&mut app, ResourceId::FleetRouter, view.clone());
    let text = draw(&mut app, 80, 24);
    assert!(text.contains("Several wired ports"), "{text}");
    assert!(text.contains("router is on."), "{text}");

    view["enabled"] = json!(false);
    put(&mut app, ResourceId::FleetRouter, view);
    let text = draw(&mut app, 80, 24);
    assert!(!text.contains("Fleet router"), "{text}");
}

#[test]
fn only_a_ground_station_asks_for_the_fleet_router() {
    for profile in ["drone", "visor", "auto"] {
        let app = hotspot_page(profile, Value::Null);
        assert!(!asks_for_the_router(&app), "{profile}");
    }
}

#[test]
fn the_fleet_router_is_shown_but_not_edited_as_single_settings() {
    let mut app = profile_app("ground_station");
    let schema = json!({"properties": {"network": {"properties": {"fleet_router": {"properties": {
        "enabled": {"type": "boolean", "default": false},
        "ssid": {"type": "string", "default": ""}
    }}}}}});
    put(&mut app, ResourceId::ConfigSchema, schema);
    let config = json!({"network": {"fleet_router": {"enabled": true, "ssid": "Field"}}});
    put(&mut app, ResourceId::Config, config);
    for key in ["enabled", "ssid"] {
        let key = format!("network.fleet_router.{key}");
        app.tabs.settings.goto_key(&mut app.core, &key);
        let text = draw(&mut app, 120, 40);
        assert!(text.contains("ados network router set"), "{text}");
        app.command(Command::Right);
        app.command(Command::Activate);
        assert!(app.core.overlays.is_empty(), "{key} opened an editor");
        assert!(app.tabs.settings.pending.is_empty(), "{key} was written");
    }
}
