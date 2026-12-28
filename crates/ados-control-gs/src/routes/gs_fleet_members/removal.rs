//! Taking a drone out of the fleet.
//!
//! * `DELETE /fleet/members/{device_id}` asks the drone to drop what it holds of
//!   this fleet, the radio key first of all, and then frees its slot. A drone
//!   that did not confirm may still answer on the slot, so the slot stays
//!   reserved ([`ados_groundlink::Removed`]) and the document lists it.
//! * `DELETE /fleet/reserved/{slot}` frees such a slot on the operator's word.
//! * [`follow_up`] goes on asking the drones of the reserved slots, and frees a
//!   slot as soon as its drone confirms or the station runs on another radio
//!   key.
//!
//! Removing a drone in flight would leave it without a ground station, so an
//! armed one is refused. One that is heard without this station knowing whether
//! it is armed is judged by the drone itself, which has its autopilot at hand:
//! it is removed only when it says it left.

use std::path::Path as FsPath;
use std::time::{Duration, Instant};

use ados_control_core::config::PairingConfig;
use ados_control_core::probe::offload;
use ados_control_core::routes::detail;
use ados_control_core::routes::error::coded;
use ados_control_core::state::AppState;
use ados_groundlink::{FleetRegistry, FleetSlot, FLEET_REGISTRY_PATH};
use ados_link_model::fleet_key;
use ados_link_model::fleet_members::{Bearer, FleetMember};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::MissedTickBehavior;

use super::actions::lane_to;
use super::lane::{LanPeer, Lane};
use super::{fleet_control, registered, FleetControl};
use crate::linked_peers::{fresh_linked_peer_rows_in, now_unix_secs, LINKED_PEERS_SIDECAR};
use crate::routes::gs_wfb_pair::fleet_registry_write;
use crate::routes::wire::Reply;

/// The drone's route that makes it leave a fleet.
const DRONE_LEAVE_PATH: &str = "/api/v1/network/fleet-leave";
/// How long a drone may take on the hotspot; the radio relay has its own bound.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a hotspot drone that did not answer is asked.
const LAN_TRIES: usize = 2;
/// How often the drones of the reserved slots are asked.
const FOLLOW_UP_EVERY: Duration = Duration::from_secs(5);

const NOT_HEARD: &str = "The drone was not heard, so it could not be asked.";

/// The `DELETE /fleet/members/{device_id}` query.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct RemoveQuery {
    /// Remove a drone that is not heard and so cannot be asked: `1` or
    /// `true`, as on every route without a body. It changes nothing for one
    /// that is heard.
    #[serde(default, deserialize_with = "one_or_true")]
    pub force: bool,
}

fn one_or_true<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    Ok(matches!(String::deserialize(value)?.as_str(), "1" | "true"))
}

/// `DELETE /fleet/members/{device_id}` answer. Fields in sorted wire order.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct MemberRemoved {
    /// The drone said it dropped the fleet's radio key and its slot, which is
    /// free again. Otherwise the slot stays reserved.
    pub confirmed: bool,
    /// Why it did not confirm, in words for the operator.
    pub reason: Option<String>,
    /// `false` when the drone was not in the fleet.
    pub removed: bool,
}

/// What is known about flying before a drone is asked to leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Armed,
    Disarmed,
    /// Heard, and nobody here knows whether it is armed.
    Unknown,
    NotHeard,
}

/// `armed_lately` holds for a drone that was armed when it was last heard, a
/// short while ago.
fn standing(member: &FleetMember, heard_on_radio: bool, armed_lately: bool) -> Standing {
    match member.armed {
        Some(true) => Standing::Armed,
        Some(false) => Standing::Disarmed,
        None if armed_lately => Standing::Armed,
        None if member.bearer != Bearer::None || heard_on_radio => Standing::Unknown,
        None => Standing::NotHeard,
    }
}

/// How a drone answered being asked to leave.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Left,
    /// It is armed, or does not know whether it is.
    Armed(String),
    /// It did not leave or did not say so, and why.
    No(String),
}

fn armed(why: impl Into<String>) -> Response {
    coded(StatusCode::CONFLICT, "E_DRONE_ARMED", why.into())
}

/// `DELETE /api/v1/ground-station/fleet/members/{device_id}`.
pub async fn delete_member(
    State(state): State<AppState>,
    Path(device_id): Path<String>,
    Query(query): Query<RemoveQuery>,
) -> Reply<MemberRemoved> {
    let Some(slot) = registered(&device_id) else {
        return Ok(Json(MemberRemoved {
            confirmed: false,
            reason: None,
            removed: false,
        }));
    };
    let control = fleet_control();
    let standing = standing(
        &control.member(&slot),
        control.heard_on_radio(&device_id),
        control.armed_lately(&device_id, Instant::now()),
    );
    let asked = match standing {
        Standing::Armed => None,
        Standing::NotHeard => Some(Asked::No(NOT_HEARD.into())),
        Standing::Disarmed | Standing::Unknown => {
            Some(ask(&lanes(&state, &control, &slot), &leave_request(&state)).await)
        }
    };
    let unconfirmed = verdict(standing, asked, query.force)?;
    let registry = FsPath::new(FLEET_REGISTRY_PATH);
    keep_removal(registry, device_id, unconfirmed)
        .await
        .map(Json)
}

/// Whether a drone in `standing` that was `asked` may go: `Ok(None)` when it
/// confirmed, `Ok` with the reason when it goes without that.
fn verdict(
    standing: Standing,
    asked: Option<Asked>,
    force: bool,
) -> Result<Option<String>, Response> {
    match (standing, asked) {
        (Standing::Armed, _) | (_, None) => {
            Err(armed("The drone is armed. Land and disarm it first."))
        }
        (Standing::NotHeard, _) if !force => Err(coded(
            StatusCode::CONFLICT,
            "E_DRONE_NOT_HEARD",
            "The drone is not heard, so it cannot be asked to drop the fleet's radio key. Turn it \
             on, or remove it by force: its slot then stays reserved until it confirms.",
        )),
        (_, Some(Asked::Left)) => Ok(None),
        (Standing::Unknown, Some(Asked::Armed(why) | Asked::No(why))) => Err(coded(
            StatusCode::CONFLICT,
            "E_DRONE_STATE_UNKNOWN",
            format!("The drone is on, and it is not known whether it is armed. {why}"),
        )),
        (_, Some(Asked::Armed(why))) => Err(armed(why)),
        (_, Some(Asked::No(why))) => Ok(Some(why)),
    }
}

/// What a drone needs to know to leave this fleet and no other: who asks, and
/// the public name of the radio key to drop.
fn leave_request(state: &AppState) -> Value {
    let configured = PairingConfig::cached(&state.pairing_paths.config);
    let gs_device_id =
        ados_protocol::identity::device_id(Some(configured.agent.device_id.as_str()));
    json!({ "gs_device_id": gs_device_id, "radio_key": radio_key() })
}

/// The public name of this station's radio key; `None` without one.
fn radio_key() -> Option<String> {
    fleet_key::name_in_use().unwrap_or_else(|error| {
        tracing::warn!(%error, "fleet_radio_key_unreadable");
        None
    })
}

/// The ways to a registered drone, the better one first.
fn lanes(state: &AppState, control: &FleetControl, slot: &FleetSlot) -> Vec<Lane> {
    let Some(first) = lane_to(state, control, slot) else {
        return Vec::new();
    };
    let relay = match &first {
        Lane::Lan(_, _, Some(relay)) => Some(Lane::Radio(
            std::sync::Arc::clone(&relay.proxy),
            relay.slot.clone(),
        )),
        _ => None,
    };
    std::iter::once(first).chain(relay).collect()
}

/// Ask a drone to leave over each of `lanes` until it answers one way or the
/// other.
async fn ask(lanes: &[Lane], request: &Value) -> Asked {
    let mut outcome = Asked::No(NOT_HEARD.into());
    for lane in lanes {
        let tries = match lane {
            Lane::Lan(..) => LAN_TRIES,
            Lane::Radio(..) => 1,
        };
        for _ in 0..tries {
            match lane.post(DRONE_LEAVE_PATH, request, LEAVE_TIMEOUT).await {
                Ok(answer) if answer.ok() && answer.body.get("left") == Some(&json!(true)) => {
                    return Asked::Left
                }
                Ok(answer)
                    if answer.body.get("error").and_then(Value::as_str) == Some("E_ARMED") =>
                {
                    return Asked::Armed(answer.reason())
                }
                Ok(answer) => {
                    outcome = Asked::No(answer.reason());
                    break;
                }
                // The request may have been lost.
                Err(error) => outcome = Asked::No(format!("The drone did not answer: {error}.")),
            }
        }
    }
    outcome
}

/// Take `device_id` out of the registry at `path`: free its slot, or reserve it
/// for the reason in `unconfirmed`.
async fn keep_removal(
    path: &FsPath,
    device_id: String,
    unconfirmed: Option<String>,
) -> Result<MemberRemoved, Response> {
    let reason = unconfirmed.clone();
    let id = device_id.clone();
    let removed = change(path, move |registry| match &unconfirmed {
        None => registry.release(&id),
        Some(reason) => registry.reserve(&id, reason, radio_key()),
    })
    .await?;
    if removed {
        tracing::info!(%device_id, unconfirmed = reason.as_deref(), "fleet_member_removed");
    }
    Ok(MemberRemoved {
        confirmed: removed && reason.is_none(),
        reason: reason.filter(|_| removed),
        removed,
    })
}

/// Change the registry at `path` and save it when `change` says it did.
async fn change(
    path: &FsPath,
    change: impl FnOnce(&mut FleetRegistry) -> bool + Send + 'static,
) -> Result<bool, Response> {
    let path = path.to_path_buf();
    let kept = offload(move || {
        let _write = fleet_registry_write();
        let mut registry = FleetRegistry::load(&path);
        if !change(&mut registry) {
            return Ok(false);
        }
        registry.persist(&path).map(|()| true)
    })
    .await;
    match kept {
        Some(Ok(changed)) => Ok(changed),
        failed => {
            tracing::error!(?failed, "fleet_removal_not_kept");
            Err(coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "E_FLEET_PERSIST_FAILED",
                "The ground station could not save the removal.",
            ))
        }
    }
}

/// `DELETE /fleet/reserved/{slot}` answer.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct SlotReleased {
    /// `false` when the slot was not reserved.
    pub released: bool,
}

/// `DELETE /api/v1/ground-station/fleet/reserved/{slot}`: free the slot of a
/// removed drone that did not confirm. The operator vouches that the drone is
/// gone: were it to come back, it would answer beside the slot's next drone.
pub async fn delete_reserved(Path(slot): Path<String>) -> Reply<SlotReleased> {
    let slot: u8 = slot
        .parse()
        .map_err(|_| detail(StatusCode::BAD_REQUEST, "A slot is a number."))?;
    let registry = FsPath::new(FLEET_REGISTRY_PATH);
    let released = change(registry, move |r| r.release_reserved(slot)).await?;
    if released {
        tracing::warn!(slot, "fleet_reserved_slot_released_by_hand");
    }
    Ok(Json(SlotReleased { released }))
}

/// Free the reservations that a new radio key of this station ended.
fn free_rekeyed(registry: &mut FleetRegistry) -> bool {
    registry.reserved().next().is_some()
        && radio_key().is_some_and(|key| registry.free_rekeyed(&key))
}

/// Go on asking the drones of the reserved slots until the process exits.
pub async fn follow_up(state: AppState) {
    let sidecar = state.paths.run_dir.join(LINKED_PEERS_SIDECAR);
    let mut tick = tokio::time::interval(FOLLOW_UP_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let heard = |id: &str| {
            let rows = fresh_linked_peer_rows_in(&sidecar, now_unix_secs());
            rows.iter().any(|row| row.device_id == id)
        };
        let ways = |slot: &FleetSlot| {
            let http = fleet_control().http.clone();
            let radio = state.aux_rpc_proxy.as_ref();
            LanPeer::of(slot)
                .map(|peer| Lane::Lan(http, peer, None))
                .into_iter()
                .chain(
                    radio
                        .filter(|_| heard(&slot.device_id))
                        .map(|proxy| Lane::Radio(std::sync::Arc::clone(proxy), slot.clone())),
                )
                .collect::<Vec<Lane>>()
        };
        let request = leave_request(&state);
        follow_up_once(FsPath::new(FLEET_REGISTRY_PATH), &request, ways).await;
    }
}

/// Ask every removed drone in the registry at `path` once, over its `ways`.
async fn follow_up_once(path: &FsPath, request: &Value, ways: impl Fn(&FleetSlot) -> Vec<Lane>) {
    // Failures are logged where they happen, and the next round tries again.
    let _ = change(path, free_rekeyed).await;
    let load = path.to_path_buf();
    let Some(registry) = offload(move || FleetRegistry::load(&load)).await else {
        return;
    };
    for (slot, _) in registry.reserved() {
        if ask(&ways(slot), request).await != Asked::Left {
            continue;
        }
        let id = slot.device_id.clone();
        if let Ok(true) = change(path, move |r| r.confirm_removed(&id)).await {
            tracing::info!(device_id = %slot.device_id, slot = slot.slot, "fleet_removal_confirmed");
        }
    }
}

#[cfg(test)]
#[path = "removal_tests.rs"]
mod tests;
