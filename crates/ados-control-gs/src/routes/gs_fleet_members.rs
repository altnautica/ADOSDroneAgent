//! The ground station's fleet: one document with every hotspot, the operator's
//! Wi-Fi router, every radio group and every drone, built once a second.
//!
//! * `GET /fleet/members` serves it; the `fleet-members` sidecar carries the
//!   same body to the other processes on the box, and is written again as soon as
//!   a drone changes link.
//! * `POST /fleet/tier` fixes a drone's tier or hands it back to the quality
//!   controller ([`gs_fleet_quality`](super::gs_fleet_quality)). A fixed tier is
//!   kept in the registry until it is handed back.
//! * [`actions`] moves drones between hotspots and radio groups and restarts
//!   their video; [`removal`] takes one out of the fleet.
//!
//! [`task`] is the pass that builds the document; [`FleetControl`] is what it
//! shares with the routes. The document holds what was measured, and
//! [`FleetControl::view`] lays what is decided over it, the link, the tier and the
//! focus of each drone, so a read right after a request already shows what the
//! request did.

use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use ados_control_core::config::PairingConfig;
use ados_control_core::probe::offload;
use ados_control_core::routes::detail;
use ados_control_core::routes::error::coded;
use ados_control_core::state::AppState;
use ados_groundlink::{FleetRegistry, FleetSlot, FLEET_REGISTRY_PATH};
use ados_link_model::encoder::VideoTier;
use ados_link_model::fleet_members::{FleetMember, FleetMembers};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::Deserialize;

use super::gs_fleet_slot::registered_slots;
use super::gs_wfb_pair::fleet_registry_write;
use super::wire::Reply;

pub mod actions;
mod air;
mod compose;
mod control;
mod identity;
pub(crate) mod lane;
mod neighbours;
mod poll;
mod radio;
pub mod removal;
mod router;
mod station_addr;
pub mod task;
mod video;
mod window;

pub use control::FleetControl;

static CONTROL: LazyLock<Arc<FleetControl>> = LazyLock::new(Arc::default);

/// This process's fleet.
pub fn fleet_control() -> Arc<FleetControl> {
    Arc::clone(&CONTROL)
}

/// The id this station has in its drones' memberships.
pub(crate) fn gs_device_id(state: &AppState) -> String {
    let configured = PairingConfig::cached(&state.pairing_paths.config);
    ados_protocol::identity::device_id(Some(configured.agent.device_id.as_str()))
}

/// Unix milliseconds now.
fn now_ms() -> u64 {
    (crate::linked_peers::now_unix_secs() * 1000.0) as u64
}

/// Whether a drone that joined over Wi-Fi counts as armed, on what
/// each drone says itself. The armed interlock asks it beside the relayed
/// MAVLink.
pub fn hotspot_drone_armed() -> bool {
    CONTROL.any_armed(Instant::now())
}

/// One registered drone as the document shows it, its name read afresh.
pub fn member_view(device_id: &str) -> Option<FleetMember> {
    let slot = registered(device_id)?;
    Some(fleet_control().member(&slot))
}

/// `device_id`'s registration.
pub(crate) fn registered(device_id: &str) -> Option<FleetSlot> {
    registered_slots()
        .into_iter()
        .find(|s| s.device_id == device_id)
}

/// The answer to a request for a drone that is not in the fleet.
pub(crate) fn unknown_drone(device_id: &str) -> Response {
    coded(
        StatusCode::NOT_FOUND,
        "E_UNKNOWN_DEVICE",
        format!("{device_id} is not a drone of this ground station"),
    )
}

/// The answer to a change of a drone that takes only signed ones.
pub(crate) fn signs_writes() -> Response {
    coded(
        StatusCode::FORBIDDEN,
        lane::SIGNS_WRITES,
        lane::SIGNS_WRITES_MESSAGE,
    )
}

/// `GET /api/v1/ground-station/fleet/members`.
pub async fn get_members() -> Reply<FleetMembers> {
    fleet_control().view().map(Json).ok_or_else(|| {
        coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "E_FLEET_NOT_READY",
            "The fleet has not been read yet. Try again in a second.",
        )
    })
}

/// The `POST /fleet/tier` body. Unknown keys are refused: a misspelt `tier`
/// would otherwise read as handing the drone back.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TierRequest {
    pub device_id: String,
    /// `thumb`, `low` or `grid`; `null` hands the drone back to the quality
    /// controller.
    pub tier: Option<VideoTier>,
}

/// `POST /api/v1/ground-station/fleet/tier`.
pub async fn post_tier(Json(body): Json<TierRequest>) -> Reply<FleetMember> {
    if body.tier == Some(VideoTier::Main) {
        return Err(coded(
            StatusCode::BAD_REQUEST,
            "E_TIER_INVALID",
            "Full quality follows focus and cannot be fixed. Use thumb, low or grid.",
        ));
    }
    let TierRequest { device_id, tier } = body;
    // Handing a drone back changes nothing on it.
    if tier.is_some() && fleet_control().refuses_writes(&device_id) {
        return Err(signs_writes());
    }
    let id = device_id.clone();
    let kept = offload(move || keep_tier(Path::new(FLEET_REGISTRY_PATH), &id, tier)).await;
    let slot = match kept {
        Some(Ok(slot)) => slot.ok_or_else(|| unknown_drone(&device_id))?,
        failed => {
            tracing::error!(%device_id, ?failed, "fleet_tier_not_kept");
            return Err(detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The tier could not be saved.",
            ));
        }
    };
    let control = fleet_control();
    control.pin(&device_id, tier);
    Ok(Json(control.member(&slot)))
}

/// Keep `tier` for `device_id` in the registry at `path`; its registration, or
/// `None` when it has none.
fn keep_tier(
    path: &Path,
    device_id: &str,
    tier: Option<VideoTier>,
) -> std::io::Result<Option<FleetSlot>> {
    let _write = fleet_registry_write();
    let mut registry = FleetRegistry::load(path);
    let Some(entry) = registry.entry_mut(device_id) else {
        return Ok(None);
    };
    entry.tier = tier;
    let slot = entry.clone();
    registry.persist(path)?;
    Ok(Some(slot))
}

#[cfg(test)]
pub(crate) mod tests;
