//! What an operator does to one drone or to the balance of the hotspots.
//!
//! A move is asked of the drone, which knows whether it is armed and refuses
//! while it is. It answers before its Wi-Fi moves and goes back by itself when
//! the other radio does not take it, so the document shows where it ended up. A
//! drone on the operator's router knows only the router's name and passphrase, so
//! it is not sent to a hotspot.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ados_control_core::routes::detail;
use ados_control_core::routes::error::coded;
use ados_control_core::state::AppState;
use ados_groundlink::FleetSlot;
use ados_link_model::fleet_members::{Bearer, FleetMember, FleetMembers, HotspotView};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::lane::{LanPeer, Lane, Relay};
use super::{fleet_control, registered, signs_writes, unknown_drone, FleetControl};
use crate::routes::gs_fleet_slot::registered_slots;
use crate::routes::gs_radio_group::{move_to_group, AskedBy};
use crate::routes::wire::Reply;

/// The drone's route that pins it to one hotspot radio.
const DRONE_MOVE_PATH: &str = "/api/v1/network/fleet-ap";
const MOVE_TIMEOUT: Duration = Duration::from_secs(8);
/// The drone's route that restarts its video. It answers once the restart has
/// shown, which can take most of this.
const DRONE_VIDEO_RESTART_PATH: &str = "/api/services/ados-video/restart";
const VIDEO_RESTART_TIMEOUT: Duration = Duration::from_secs(40);

/// The way to ask a drone something now: the hotspot while that is there, also
/// for a drone whose traffic was moved off it, else the radio.
pub(crate) fn lane_to(state: &AppState, control: &FleetControl, slot: &FleetSlot) -> Option<Lane> {
    let (on_wifi, bearer) = {
        let bearers = control.bearers.lock();
        let id = slot.device_id.as_str();
        (bearers.answers_on_wifi(id), bearers.bearer(id))
    };
    if on_wifi {
        if let Some(peer) = LanPeer::of(slot) {
            let proxy = state.aux_rpc_proxy.as_ref();
            let relay = proxy.filter(|_| control.heard_on_radio(&slot.device_id));
            let relay = relay.map(|proxy| {
                Box::new(Relay {
                    proxy: Arc::clone(proxy),
                    slot: slot.clone(),
                })
            });
            return Some(Lane::Lan(control.http.clone(), peer, relay));
        }
    }
    let proxy = Arc::clone(state.aux_rpc_proxy.as_ref()?);
    (bearer == Bearer::Rtl).then(|| Lane::Radio(proxy, slot.clone()))
}

/// The `POST /fleet/members/{device_id}/move` body: exactly one of the two.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveRequest {
    /// The hotspot radio to move to.
    #[serde(default)]
    pub ap_id: Option<String>,
    /// The long-range radio group to move to.
    #[serde(default)]
    pub group: Option<String>,
}

/// `POST /fleet/members/{device_id}/move` answer. Fields in sorted wire order.
#[derive(Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct MoveResult {
    /// The drone agreed and is moving.
    pub moved: bool,
    /// Why it did not, in words for the operator.
    pub reason: Option<String>,
}

impl MoveResult {
    pub(crate) fn moves() -> Self {
        Self {
            moved: true,
            reason: None,
        }
    }

    pub(crate) fn stays(reason: impl Into<String>) -> Self {
        Self {
            moved: false,
            reason: Some(reason.into()),
        }
    }
}

/// How a drone answered being asked to move.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asked {
    Moving,
    Armed(String),
    Refused(String),
    /// It takes only signed writes, and the radio does not hear it.
    Signs,
}

/// `POST /api/v1/ground-station/fleet/members/{device_id}/move`.
pub async fn post_move(
    State(state): State<AppState>,
    Path(device_id): Path<String>,
    Json(body): Json<MoveRequest>,
) -> Reply<MoveResult> {
    let ap_id = match (body.ap_id, body.group) {
        (Some(ap_id), None) => ap_id,
        (None, Some(group)) => {
            let slot = registered(&device_id).ok_or_else(|| unknown_drone(&device_id))?;
            if fleet_control().refuses_writes(&device_id) {
                return Err(signs_writes());
            }
            let moved = move_to_group(&state, &slot, &group, AskedBy::Operator).await;
            return Ok(Json(moved));
        }
        _ => {
            return Err(detail(
                StatusCode::BAD_REQUEST,
                "Give either ap_id or group.",
            ))
        }
    };
    let slot = registered(&device_id).ok_or_else(|| unknown_drone(&device_id))?;
    let control = fleet_control();
    let hotspots = control.view().map(|doc| doc.hotspots).unwrap_or_default();
    let bssid = match destination(&control.member(&slot), &hotspots, &ap_id) {
        Ok(bssid) => bssid,
        Err(Stays::OnRouter) => return Err(on_router()),
        Err(Stays::Because(reason)) => return Ok(Json(MoveResult::stays(reason))),
    };
    match ask(&state, &control, &slot, &bssid).await {
        Asked::Moving => Ok(Json(MoveResult::moves())),
        Asked::Armed(reason) | Asked::Refused(reason) => Ok(Json(MoveResult::stays(reason))),
        Asked::Signs => Err(signs_writes()),
    }
}

/// Why a drone is not asked to move to a hotspot.
#[derive(Debug, PartialEq, Eq)]
enum Stays {
    OnRouter,
    Because(String),
}

impl From<&str> for Stays {
    fn from(reason: &str) -> Self {
        Self::Because(reason.into())
    }
}

impl From<String> for Stays {
    fn from(reason: String) -> Self {
        Self::Because(reason)
    }
}

/// The answer to moving a drone from the operator's router to a hotspot.
fn on_router() -> Response {
    coded(
        StatusCode::CONFLICT,
        "E_ON_ROUTER",
        "This drone is on the router. It can only be moved to a hotspot with a new join file.",
    )
}

/// The BSSID `member` would move to, or why it cannot.
fn destination(
    member: &FleetMember,
    hotspots: &[HotspotView],
    ap_id: &str,
) -> Result<String, Stays> {
    if member.via_router {
        return Err(Stays::OnRouter);
    }
    if member.armed == Some(true) {
        return Err("The drone is armed. Disarm it to move it.".into());
    }
    if member.bearer != Bearer::Wifi {
        return Err("The drone is not on the hotspot right now.".into());
    }
    let radio = hotspots
        .iter()
        .find(|h| h.id == ap_id)
        .ok_or_else(|| format!("This ground station has no hotspot called {ap_id}."))?;
    if member.ap_id.as_deref() == Some(ap_id) {
        return Err("The drone is already on this hotspot.".into());
    }
    if radio.stations.is_some_and(|n| n >= radio.max_stations) {
        return Err(format!("Hotspot {ap_id} is full.").into());
    }
    let bssid = radio.bssid.clone().filter(|_| radio.up);
    bssid.ok_or_else(|| format!("Hotspot {ap_id} is not running.").into())
}

/// Ask the drone on `slot` to move to the radio at `bssid`.
async fn ask(state: &AppState, control: &FleetControl, slot: &FleetSlot, bssid: &str) -> Asked {
    match lane_to(state, control, slot) {
        Some(lane @ Lane::Lan(..)) => ask_over(&lane, bssid).await,
        _ => Asked::Refused("The drone is not on the hotspot right now.".into()),
    }
}

async fn ask_over(lane: &Lane, bssid: &str) -> Asked {
    let body = json!({ "bssid": bssid });
    match lane.post(DRONE_MOVE_PATH, &body, MOVE_TIMEOUT).await {
        Ok(answer) if answer.ok() => Asked::Moving,
        Ok(answer) if answer.signs_writes() => Asked::Signs,
        Ok(answer) if answer.body.get("error").and_then(Value::as_str) == Some("E_ARMED") => {
            Asked::Armed(answer.reason())
        }
        Ok(answer) => Asked::Refused(answer.reason()),
        Err(error) => Asked::Refused(format!("The drone could not be asked: {error}.")),
    }
}

/// `POST /fleet/rebalance` answer. Fields in sorted wire order.
#[derive(Debug, Default, PartialEq, Serialize, schemars::JsonSchema)]
pub struct RebalanceResult {
    /// The drones that are moving.
    pub moved: Vec<String>,
    /// The drones that would have moved but are armed.
    pub skipped_armed: Vec<String>,
}

/// `POST /api/v1/ground-station/fleet/rebalance`.
pub async fn post_rebalance(State(state): State<AppState>) -> Json<RebalanceResult> {
    let control = fleet_control();
    let Some(doc) = control.view() else {
        return Json(RebalanceResult::default());
    };
    let slots = registered_slots();
    let result = rebalance(&doc, |device_id, bssid| {
        let slot = slots.iter().find(|s| s.device_id == device_id).cloned();
        let (state, control) = (&state, &control);
        async move {
            match slot {
                Some(slot) => ask(state, control, &slot, &bssid).await,
                None => Asked::Refused("no longer registered".into()),
            }
        }
    })
    .await;
    Json(result)
}

/// How many drones each running hotspot should carry: an even share, with what
/// is left over staying where the most drones already are.
fn shares(carried: &BTreeMap<&str, Vec<&FleetMember>>) -> BTreeMap<String, usize> {
    let total: usize = carried.values().map(Vec::len).sum();
    let mut fullest: Vec<&&str> = carried.keys().collect();
    fullest.sort_by_key(|id| std::cmp::Reverse(carried[**id].len()));
    let (even, left_over) = (total / carried.len().max(1), total % carried.len().max(1));
    fullest
        .into_iter()
        .enumerate()
        .map(|(n, id)| (id.to_string(), even + usize::from(n < left_over)))
        .collect()
}

/// Even out the hotspots, one drone at a time through `ask`. Drones nobody is
/// focused on go first; an armed drone stays and is reported.
async fn rebalance<F, Fut>(doc: &FleetMembers, ask: F) -> RebalanceResult
where
    F: Fn(String, String) -> Fut,
    Fut: std::future::Future<Output = Asked>,
{
    let mut result = RebalanceResult::default();
    let radios: Vec<(&HotspotView, &String)> = doc
        .hotspots
        .iter()
        .filter(|h| h.up)
        .filter_map(|h| Some((h, h.bssid.as_ref()?)))
        .collect();
    let mut carried: BTreeMap<&str, Vec<&FleetMember>> = radios
        .iter()
        .map(|(h, _)| (h.id.as_str(), Vec::new()))
        .collect();
    for member in doc.members.iter().filter(|m| m.bearer == Bearer::Wifi) {
        if let Some(on) = member.ap_id.as_deref().and_then(|id| carried.get_mut(id)) {
            on.push(member);
        }
    }
    let shares = shares(&carried);
    // The places free on each radio below its share.
    let mut room: Vec<(&String, usize)> = radios
        .iter()
        .map(|(h, bssid)| {
            let most = shares[&h.id].min(h.max_stations as usize);
            (*bssid, most.saturating_sub(carried[h.id.as_str()].len()))
        })
        .collect();
    for (radio, mut members) in carried {
        let mut over = members.len().saturating_sub(shares[radio]);
        members.sort_by_key(|m| (m.focus, std::cmp::Reverse(m.slot)));
        for member in members {
            let place = room.iter_mut().find(|(_, free)| *free > 0);
            let (Some((bssid, free)), true) = (place, over > 0) else {
                break;
            };
            let id = member.device_id.clone();
            if member.armed == Some(true) {
                result.skipped_armed.push(id);
                continue;
            }
            match ask(id.clone(), bssid.to_string()).await {
                Asked::Moving => {
                    result.moved.push(id);
                    *free -= 1;
                    over -= 1;
                }
                Asked::Armed(_) => result.skipped_armed.push(id),
                Asked::Refused(reason) => {
                    tracing::info!(device_id = %id, %reason, "fleet_rebalance_drone_stays");
                }
                Asked::Signs => {
                    tracing::info!(device_id = %id, "fleet_rebalance_drone_signs_writes");
                }
            }
        }
    }
    result
}

/// `POST /fleet/members/{device_id}/restart-video` answer.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct VideoRestarted {
    pub restarted: bool,
}

/// `POST /api/v1/ground-station/fleet/members/{device_id}/restart-video`: a 200
/// once the drone's video has restarted, else the drone's own reason.
pub async fn post_restart_video(
    State(state): State<AppState>,
    Path(device_id): Path<String>,
) -> Reply<VideoRestarted> {
    let slot = registered(&device_id).ok_or_else(|| unknown_drone(&device_id))?;
    let Some(lane) = lane_to(&state, &fleet_control(), &slot) else {
        return Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            "The drone is not reachable right now.",
        ));
    };
    let answer = lane
        .post(DRONE_VIDEO_RESTART_PATH, &json!({}), VIDEO_RESTART_TIMEOUT)
        .await
        .map_err(|e| {
            detail(
                StatusCode::GATEWAY_TIMEOUT,
                format!("The drone could not be asked: {e}."),
            )
        })?;
    if answer.signs_writes() {
        return Err(signs_writes());
    }
    if !answer.ok() {
        return Err(detail(StatusCode::CONFLICT, answer.reason()));
    }
    // The drone answers 200 with its verdict in the body.
    match answer.body.get("status").and_then(Value::as_str) {
        Some("ok") => Ok(Json(VideoRestarted { restarted: true })),
        _ => Err(detail(
            StatusCode::BAD_GATEWAY,
            answer
                .body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("The drone's video did not restart."),
        )),
    }
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
