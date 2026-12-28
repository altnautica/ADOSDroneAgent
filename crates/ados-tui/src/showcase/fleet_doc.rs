//! A ground station's fleet as its routes report it: two hotspots and any
//! number of drones, of which the second is in focus, the third is armed and
//! has the station's controls, the fifth has a fixed tier and the last two (of
//! 24) are switched off.

use serde_json::{json, Value};

use super::fixtures::now_ms;

fn member(slot: u8, now: i64) -> Value {
    let i = i64::from(slot);
    let id = format!("drone-{slot:04}");
    let name = format!("ados-{slot:04}");
    if slot > 22 {
        return json!({
            "slot": slot, "device_id": id, "name": name, "bearer": "none", "ap_id": null, "group": null,
            "armed": null, "battery_pct": null, "system_id": null, "system_id_conflict": false, "signal_dbm": null,
            "rx_mbps": null, "retry_pct": null, "tier": "grid", "tier_pinned": false, "focus": false,
            "video": {"grid_kbps": null, "main_kbps": null, "last_frame_age_ms": null,
                      "grid_path": null, "main_path": null},
            "detections_hz": null, "last_seen_ms": now - 720_000
        });
    }
    let focus = slot == 2;
    let tier = match slot {
        2 => "main",
        5 => "low",
        _ => "grid",
    };
    json!({
        "slot": slot, "device_id": id, "name": name, "bearer": "wifi",
        "ap_id": if slot % 2 == 1 { "a" } else { "b" }, "group": null,
        "armed": slot == 3, "battery_pct": 97.0 - (i * 3) as f64, "system_id": slot, "system_id_conflict": false,
        "signal_dbm": -48 - (i * 7) % 23, "rx_mbps": 86.0 + (i * 31 % 140) as f64,
        "retry_pct": (i * 5 % 12) as f64, "tier": tier, "tier_pinned": slot == 5, "focus": focus,
        "video": {
            "grid_kbps": 780.0 + (i * 13 % 40) as f64,
            "main_kbps": focus.then_some(3950.0),
            "last_frame_age_ms": 40 + i,
            "grid_path": format!("d{slot:02}-grid"), "main_path": format!("d{slot:02}-main")
        },
        "detections_hz": 10.0, "last_seen_ms": now - 200
    })
}

/// `GET /api/v1/ground-station/fleet/members` with `n` drones.
pub(crate) fn members(n: u8) -> Value {
    let offline = n.saturating_sub(22);
    json!({
        "v": 1,
        "summary": {"drones": n, "wifi": n - offline, "rtl": 0, "offline": offline,
                    "focus_used": u8::from(n >= 2), "focus_max": 4},
        "hotspots": [hotspot("a", 36, 11, 31.0), hotspot("b", 149, 11, 28.0)],
        "radio_groups": [],
        "reserved": [],
        "selected": (n >= 3).then_some("drone-0003"),
        "members": (1..=n).map(|slot| member(slot, now_ms())).collect::<Vec<_>>()
    })
}

/// The ground station's address on the router.
pub(crate) const ROUTER_ADDR: &str = "192.168.50.10";

/// `GET /api/v1/ground-station/fleet/members` with nine drones on a router of
/// two access points, the second of which is short of airtime.
pub(crate) fn router_members() -> Value {
    let mut doc = members(9);
    doc["hotspots"] = json!([]);
    doc["router"] = json!({
        "ssid": "Field", "addr": ROUTER_ADDR, "problem": null,
        "aps": [
            {"id": "router-020000000101", "bssid": "02:00:00:00:01:01", "drones": 5, "down": 0},
            {"id": "router-020000000102", "bssid": "02:00:00:00:01:02", "drones": 4, "down": 1}
        ]
    });
    for member in doc["members"].as_array_mut().into_iter().flatten() {
        member["ap_id"] = Value::Null;
        member["via_router"] = json!(true);
    }
    doc
}

fn hotspot(id: &str, channel: u16, stations: u32, busy: f64) -> Value {
    json!({
        "id": id, "iface": format!("wlan{channel}"), "bssid": null, "up": true, "error": null,
        "channel": channel, "width_mhz": 80, "standard": "ac", "stations": stations,
        "max_stations": 13, "busy_pct": busy
    })
}

/// The four long-range radio groups, one with an adapter that is down.
pub(crate) fn radio_groups() -> Value {
    let groups = [
        ("g1", 149, true),
        ("g2", 153, true),
        ("g3", 161, false),
        ("g4", 165, true),
    ];
    groups
        .map(|(id, channel, spare_up)| {
            json!({
                "id": id, "channel": channel, "drones": 0, "busy_pct": 3.0, "loss_pct": null,
                "adapters": [{"id": "r1", "role": "rxtx", "up": true},
                             {"id": "r5", "role": "rx", "up": spare_up}]
            })
        })
        .into()
}

/// `GET /api/v1/ground-station/fleet/invite` while a join file is live.
pub(crate) fn invite() -> Value {
    json!({"active": true, "expires_at": now_ms() / 1000 + 85_290, "uses": 5, "max_uses": 24, "joined": []})
}
