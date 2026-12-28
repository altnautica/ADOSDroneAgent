//! The Hotspot page's Fleet router block: the Wi-Fi router a ground station
//! also runs its fleet over, read-only. Drawn while the router is on.

use serde_json::{json, Value};

use super::kit;
use crate::app::Core;
use crate::poll::{ResourceId, Sub};
use crate::settings::config_rows::FLEET_ROUTER_SETUP;
use crate::settings::row::EditRow;
use crate::settings::rows_view::{note, Item};
use crate::settings::schema::Kind;

const EVERY_MS: u64 = 5000;

fn applies(core: &Core) -> bool {
    core.profile() == "ground_station"
}

/// The router's subscription; `None` on a node that is not a ground station.
pub fn sub(core: &Core) -> Option<Sub> {
    applies(core).then(|| {
        Sub::every_ms(
            ResourceId::FleetRouter,
            "/api/v1/ground-station/network/fleet-router",
            EVERY_MS,
        )
    })
}

/// `text` broken between words into lines of at most `width` columns.
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

fn row(key: &str, label: &str, help: &str, value: Option<&str>) -> Item {
    Item::Row(EditRow {
        read_only: true,
        ..kit::row(
            key,
            label,
            help,
            Kind::Str { pattern: None },
            value.map(|v| json!(v)),
        )
    })
}

/// The block's lines, its texts broken to `width` columns. Empty while the
/// router is off.
pub fn items(core: &Core, width: usize) -> Vec<Item> {
    if !applies(core) {
        return Vec::new();
    }
    let Some(view) = core.value(&ResourceId::FleetRouter) else {
        let failed = core
            .slot(&ResourceId::FleetRouter)
            .is_some_and(|s| s.error.is_some());
        return failed
            .then(|| kit::resource_note(core, &ResourceId::FleetRouter, "the fleet router"))
            .flatten()
            .into_iter()
            .collect();
    };
    if view.get("enabled").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let mut items = vec![
        Item::Header("Fleet router".into()),
        row(
            "router_ssid",
            "Wi-Fi name",
            "The router's Wi-Fi network that drones join.",
            kit::text(Some(view), "ssid"),
        ),
        row(
            "router_addr",
            "This computer's address",
            "Where drones reach this ground station. Reserve this address in the router.",
            kit::text(Some(view), "addr"),
        ),
    ];
    let warnings = view.get("warnings").and_then(Value::as_array);
    let texts = kit::text(Some(view), "problem")
        .into_iter()
        .chain(warnings.into_iter().flatten().filter_map(Value::as_str));
    for text in texts {
        // Two columns of indent before each line.
        let lines = wrapped(text, width.saturating_sub(2));
        items.extend(lines.into_iter().map(|l| note(core, l, true)));
    }
    items.push(note(core, FLEET_ROUTER_SETUP, false));
    items
}
