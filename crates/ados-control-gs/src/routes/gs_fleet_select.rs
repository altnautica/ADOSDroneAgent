//! `POST /api/v1/ground-station/fleet/select`: the drone this station's own
//! cockpit, plugged-in controller and screens are about.
//!
//! Selecting costs nothing on any link and changes no drone's video: every
//! drone is received whatever is selected, and quality follows focus
//! ([`gs_fleet_focus`](super::gs_fleet_focus)). It works for a drone on any link,
//! or on none. The choice is kept by [`ados_link_model::selection`] and outlives a
//! restart; `GET /fleet/members` shows it as `selected`, and `GET
//! /api/v1/pilot/target` says whether the selected drone can be flown.
//!
//! Taking the station's controller off an armed drone while its sticks are in
//! use is refused once, with `E_STICKS_IN_USE`, so that whoever holds them is
//! asked first; `confirm` does it.

use std::path::Path;

use ados_control_core::routes::detail;
use ados_control_core::routes::error::coded;
use ados_control_core::state::AppState;
use ados_groundlink::{FleetRegistry, FleetSlot};
use ados_link_model::control_mode::{wall_ms, GsInputState};
use ados_link_model::selection::{self, SELECTION_FILE};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::gs_fleet_members::{fleet_control, unknown_drone};
use super::gs_fleet_slot::registered_slots;
use super::wire::Reply;

/// The `POST /fleet/select` body. Unknown keys are refused: a misspelt
/// `device_id` would otherwise read as selecting nothing.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectRequest {
    /// The drone to select; `null` selects none.
    pub device_id: Option<String>,
    /// Select although the station's controller is flying an armed drone now.
    #[serde(default)]
    pub confirm: bool,
}

/// `POST /fleet/select` answer.
#[derive(Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct Selected {
    /// The drone selected now: the one asked for, or with none asked for the
    /// only drone there is. `null` with several.
    pub device_id: Option<String>,
}

/// The armed drone the station's controller is flying now, by its device id.
fn flown_armed(input: Option<GsInputState>, armed: impl Fn(&str) -> bool) -> Option<String> {
    let input = input.filter(|i| i.streaming)?;
    input.target_device.filter(|id| armed(id))
}

/// Keep the choice at `path`. Blocking.
fn select(
    path: &Path,
    slots: &[FleetSlot],
    body: &SelectRequest,
    flown: Option<&str>,
) -> Result<Selected, Response> {
    if let Some(id) = &body.device_id {
        if !slots.iter().any(|s| s.device_id == *id) {
            return Err(unknown_drone(id));
        }
    }
    let after = selection::chosen(slots, body.device_id.as_deref(), |s| &s.device_id);
    let after = after.map(|s| s.device_id.clone());
    if !body.confirm && flown.is_some() && flown != after.as_deref() {
        return Err(coded(
            StatusCode::CONFLICT,
            "E_STICKS_IN_USE",
            "The controller is flying an armed drone. It stops flying it when you select another.",
        ));
    }
    selection::store(path, body.device_id.as_deref()).map_err(|e| {
        tracing::error!(error = %e, path = %path.display(), "fleet_selection_not_kept");
        detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The selection could not be saved: {e}"),
        )
    })?;
    tracing::info!(
        device_id = body.device_id.as_deref(),
        "fleet_drone_selected"
    );
    Ok(Selected { device_id: after })
}

/// Keep the station's controls on the fleet's only drone when another one joins.
///
/// Nobody has to select an only drone, so nothing says that it is the one being
/// flown, and with a second one registered the sticks would let go of it in the
/// air. Called with the registry before and after, before the latter is written:
/// the controls then never see several drones and no selection, or one left from a
/// drone that only now comes back. Blocking.
pub(super) fn keep_only_drone(registry_path: &Path, before: &FleetRegistry, after: &FleetRegistry) {
    let mut held = before.slots();
    let (Some(only), None) = (held.next(), held.next()) else {
        return;
    };
    let Some(file) = Path::new(SELECTION_FILE).file_name() else {
        return;
    };
    let path = registry_path.with_file_name(file);
    let id = only.device_id.as_str();
    if after.len() < 2 || selection::load(&path).as_deref() == Some(id) {
        return;
    }
    match selection::store(&path, Some(id)) {
        Ok(()) => tracing::info!(device_id = id, "fleet_only_drone_selected"),
        Err(e) => tracing::error!(error = %e, device_id = id, "fleet_selection_not_kept"),
    }
}

/// `POST /api/v1/ground-station/fleet/select`.
pub async fn post_select(
    State(state): State<AppState>,
    Json(body): Json<SelectRequest>,
) -> Reply<Selected> {
    let members = fleet_control().view();
    let input_file = state
        .paths
        .run_dir
        .join(ados_protocol::paths::GS_INPUT_STATE_JSON);
    let work = move || {
        let input = GsInputState::load_fresh(&input_file, wall_ms());
        let flown = flown_armed(input, |id| {
            let mut drones = members.iter().flat_map(|doc| &doc.members);
            drones.any(|m| m.device_id == id && m.armed == Some(true))
        });
        let path = Path::new(SELECTION_FILE);
        select(path, &registered_slots(), &body, flown.as_deref())
    };
    let done = ados_control_core::probe::offload(work).await;
    done.unwrap_or_else(|| {
        Err(detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The selection could not be saved.",
        ))
    })
    .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_groundlink::LanLink;
    use ados_link_model::control_mode::{ControlMode, ModeSource};

    fn fleet() -> Vec<FleetSlot> {
        let drone = |slot, lan| FleetSlot {
            slot,
            device_id: format!("drone-{slot:04}"),
            lan,
            ..Default::default()
        };
        // The second one is reached over Wi-Fi alone.
        let lan = LanLink {
            addr: [192, 168, 4, 21].into(),
            api_key: "k".into(),
        };
        vec![drone(1, None), drone(2, Some(lan))]
    }

    fn ask(device_id: Option<&str>, confirm: bool) -> SelectRequest {
        SelectRequest {
            device_id: device_id.map(str::to_string),
            confirm,
        }
    }

    #[test]
    fn a_wifi_drone_is_selected_and_an_unregistered_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet-selection.json");
        let fleet = fleet();
        let now = |body: &SelectRequest| select(&path, &fleet, body, None);
        let selected = now(&ask(Some("drone-0002"), false)).unwrap();
        assert_eq!(selected.device_id.as_deref(), Some("drone-0002"));
        // What a restarted service reads.
        assert_eq!(selection::load(&path).as_deref(), Some("drone-0002"));

        let refused = now(&ask(Some("drone-0009"), true)).unwrap_err();
        assert_eq!(refused.status(), StatusCode::NOT_FOUND);
        assert_eq!(selection::load(&path).as_deref(), Some("drone-0002"));

        // Selecting none leaves none with several drones, and the only one
        // otherwise.
        assert_eq!(now(&ask(None, false)).unwrap().device_id, None);
        let alone = select(&path, &fleet[..1], &ask(None, false), None).unwrap();
        assert_eq!(alone.device_id.as_deref(), Some("drone-0001"));
    }

    #[test]
    fn the_only_drone_stays_the_one_flown_when_another_joins() {
        let dir = tempfile::tempdir().unwrap();
        let (registry, path) = (
            dir.path().join("fleet.json"),
            dir.path().join("fleet-selection.json"),
        );
        let fleet = |ids: &[&str]| {
            let mut fleet = FleetRegistry::default();
            for id in ids {
                fleet.allocate(id).unwrap();
            }
            fleet
        };
        let (none, one) = (fleet(&[]), fleet(&["drone-0001"]));
        let two = fleet(&["drone-0001", "drone-0002"]);
        keep_only_drone(&registry, &none, &one);
        keep_only_drone(&registry, &one, &one);
        assert_eq!(selection::load(&path), None, "nothing to hold on to yet");
        keep_only_drone(&registry, &one, &two);
        assert_eq!(selection::load(&path).as_deref(), Some("drone-0001"));
        // The second was selected once and removed: it comes back, and the sticks
        // stay where they are.
        selection::store(&path, Some("drone-0002")).unwrap();
        keep_only_drone(&registry, &one, &two);
        assert_eq!(selection::load(&path).as_deref(), Some("drone-0001"));
        // With several, the operator's choice is theirs.
        selection::store(&path, Some("drone-0002")).unwrap();
        let three = fleet(&["drone-0001", "drone-0002", "drone-0003"]);
        keep_only_drone(&registry, &two, &three);
        assert_eq!(selection::load(&path).as_deref(), Some("drone-0002"));
    }

    #[test]
    fn leaving_an_armed_drone_with_the_sticks_in_use_asks_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet-selection.json");
        let fleet = fleet();
        let flown = Some("drone-0001");
        let refused = select(&path, &fleet, &ask(Some("drone-0002"), false), flown).unwrap_err();
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        assert_eq!(selection::load(&path), None);
        assert!(select(&path, &fleet, &ask(None, false), flown).is_err());
        // Naming the drone being flown changes nothing for the pilot.
        select(&path, &fleet, &ask(flown, false), flown).unwrap();
        select(&path, &fleet, &ask(Some("drone-0002"), true), flown).unwrap();
        assert_eq!(selection::load(&path).as_deref(), Some("drone-0002"));
    }

    #[test]
    fn a_drone_is_flown_only_while_sticks_stream_to_it_and_it_is_armed() {
        let input = |streaming, target: Option<&str>| GsInputState {
            v: 1,
            ts_ms: 0,
            native_sticks: true,
            pilot_relay: true,
            streaming,
            control_mode: ControlMode::Ados,
            control_mode_source: ModeSource::Default,
            controller: None,
            rc_arm_block: None,
            target_device: target.map(str::to_owned),
            target_block: None,
        };
        let (one, two) = (Some("drone-0001"), Some("drone-0002"));
        let armed = |id: &str| id == "drone-0001";
        let flown = |input: GsInputState| flown_armed(Some(input), armed);
        assert_eq!(flown(input(true, one)).as_deref(), one);
        assert_eq!(flown(input(true, two)), None);
        assert_eq!(flown(input(false, one)), None);
        assert_eq!(flown(input(true, None)), None);
        assert_eq!(flown_armed(None, armed), None);
    }

    #[test]
    fn a_misspelt_key_does_not_read_as_selecting_nobody() {
        let parse = serde_json::from_str::<SelectRequest>;
        assert!(parse(r#"{"device":"drone-0001"}"#).is_err());
        assert_eq!(parse(r#"{"device_id":null}"#).unwrap().device_id, None);
    }
}
