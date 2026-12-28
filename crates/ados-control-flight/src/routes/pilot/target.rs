//! `GET /api/v1/pilot/target`: which drone this node's own cockpit flies.
//!
//! A ground station holds a fleet, and its cockpit names the drone on every
//! pilot frame. This answers with the device id of the drone selected on the
//! station, or why there is none. On a drone the cockpit flies the
//! node it is served from, and names nobody.

use std::path::Path;
use std::time::SystemTime;

use ados_link_model::pilot_target::{read_members, select, TargetBlock};
use ados_link_model::selection::{self, SELECTION_FILE};
use axum::extract::State;
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;

use ados_control_core::routes::gate::is_ground_station;
use ados_control_core::state::AppState;

/// The drone a cockpit on this node flies.
#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub struct PilotTargetView {
    /// Why nothing may be sent; `null` while there is a drone to fly.
    pub block: Option<TargetBlock>,
    /// The drone to name on every frame (`target_device`); `null` while
    /// `block` is set, and on a drone.
    pub device_id: Option<String>,
    /// Frames must name a drone: this node is a ground station.
    pub ground_station: bool,
}

fn view(ground_station: bool, run_dir: &Path, chosen: &Path, now: SystemTime) -> PilotTargetView {
    let target = ground_station.then(|| {
        let members = read_members(run_dir, now);
        select(members.as_ref(), selection::load(chosen).as_deref())
    });
    PilotTargetView {
        block: target.as_ref().and_then(|t| t.as_ref().err().copied()),
        device_id: target.and_then(Result::ok),
        ground_station,
    }
}

/// `GET /api/v1/pilot/target`.
pub async fn get_pilot_target(State(state): State<AppState>) -> Json<PilotTargetView> {
    Json(view(
        is_ground_station(&state),
        &state.paths.run_dir,
        Path::new(SELECTION_FILE),
        SystemTime::now(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::paths::FLEET_MEMBERS_JSON;
    use serde_json::json;

    fn member(slot: u8) -> serde_json::Value {
        json!({
            "ap_id": null, "armed": null, "bearer": "wifi", "detections_hz": null,
            "device_id": format!("drone-{slot:04}"), "focus": false, "group": null,
            "last_seen_ms": null, "moving": false, "name": "", "retry_pct": null, "rx_mbps": null,
            "signal_dbm": null, "slot": slot, "system_id": 1, "system_id_conflict": true,
            "tier": "grid", "tier_pinned": false, "via_router": false,
            "video": {"grid_kbps": null, "grid_path": null, "last_frame_age_ms": null,
                      "main_kbps": null, "main_path": null},
        })
    }

    #[test]
    fn a_ground_station_names_the_selected_drone_or_says_why_not() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let chosen = dir.path().join("fleet-selection.json");
        let ask = || serde_json::to_value(view(true, dir.path(), &chosen, now)).unwrap();
        assert_eq!(ask()["block"], "no_fleet_table");
        let doc = json!({"hotspots": [], "members": [member(1), member(2)], "radio_groups": [],
            "reserved": [],
            "selected": null,
            "summary": {"drones": 2, "focus_max": 4, "focus_used": 0, "offline": 0, "rtl": 0,
                        "wifi": 2}, "v": 1});
        std::fs::write(dir.path().join(FLEET_MEMBERS_JSON), doc.to_string()).unwrap();
        assert_eq!(ask()["block"], "none_selected");
        selection::store(&chosen, Some("drone-0002")).unwrap();
        let drone = json!({"block": null, "device_id": "drone-0002", "ground_station": true});
        assert_eq!(ask(), drone);
        // The control service restarts: the table is gone, the selection is not.
        std::fs::remove_file(dir.path().join(FLEET_MEMBERS_JSON)).unwrap();
        assert_eq!(ask(), drone);
        // A drone's own cockpit names nobody.
        let own = view(false, dir.path(), &chosen, now);
        assert_eq!((own.device_id, own.block), (None, None));
    }
}
