//! Joining the fleet over this station's own hotspot, with no step on the drone.
//!
//! - **`POST .../fleet/invite`** mints the join file an operator copies to the
//!   drones, replacing the one before; **`GET`** says who used it; **`DELETE`**
//!   ends it.
//! - **`GET .../fleet/join`** gives a joining drone a challenge and **`POST`**
//!   registers it. They are the public routes here: a joining drone holds no key
//!   of this station.
//! - **`PUT .../fleet/members/{device_id}`** renames a drone.
//!
//! ## Who is admitted
//!
//! Only a caller on the hotspot itself is heard, at the address its connection
//! comes from; a refused caller is limited per address. A new drone presents
//! the token of the live invite and takes one of its uses. A drone whose id is
//! in the registry keeps its slot and takes none, but has to prove it is that
//! drone: with the pairing key it registered last. One known over the radio only
//! has no such key and shows its relay secret, while it is not in the air. No token replaces that proof, since every drone and
//! everyone with a join file holds one. The proof needs no token in turn, which
//! lets a drone whose address changed say so months after the token expired.
//! A drone that was removed (`gs_fleet_members::removal`) joins as a new one.
//!
//! Two drones with one device id are a copied card. While the registered one
//! answers at its address, the other is refused and the slot stays where it is.
//! Nor does anybody get the address of a drone that answers there.
//!
//! ## What the hotspot sees
//!
//! Everyone on the hotspot can read everything sent there, so a join and its
//! answer are sealed with this station's own key ([`STATION_KEY_FILE`]; see
//! `ados_link_model::join_seal`). A join answers one challenge, once, and names
//! the address it comes from, so neither a recorded one nor one passed on by
//! somebody else is worth anything. An admitted drone's answer also carries the
//! fleet's radio key, so its long-range radio needs no bind.
//!
//! The token and the drone's key are never answered or logged. The registry
//! keeps the key because the station's calls to the drone are made with it; the
//! invite keeps only the token's digest.

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};

use ados_control_core::routes::error::coded;
use ados_control_core::serve::{LocalAddr, PeerAddr};
use ados_control_core::state::AppState;
use ados_groundlink::{FleetRegistry, FleetSlot, FLEET_REGISTRY_PATH};
use ados_link_model::config::{WfbConfig, CONFIG_POINTER};
use ados_link_model::fleet_key::{self, NoDroneHalf};
use ados_link_model::fleet_members::FleetMember;
use ados_protocol::fleet_join::{
    JoinChallenge, JoinFile, JoinRadio, SealedAnswer, SealedJoin, MAX_USES, STATION_KEY_FILE,
};
use ados_protocol::radio_groups::{GroupMove, MoveState, RadioGroupsDoc};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};

use crate::linked_peers::{fresh_linked_peer_rows_in, now_unix_secs, LINKED_PEERS_SIDECAR};
use crate::routes::gs_fleet_members::{fleet_control, member_view, unknown_drone};
use crate::routes::gs_wfb_pair::fleet_registry_write;
use crate::routes::wire::Reply;

mod desk;
mod invite;
mod refusal;
#[cfg(test)]
mod tests;

pub use desk::{HotspotFacts, JoinDesk};
use invite::Invite;
pub use refusal::Refusal;

/// The live invite, beside the registry it admits drones to.
const FLEET_INVITE_PATH: &str = "/var/lib/ados/fleet-invite.json";

/// The largest join request read, in bytes.
pub const JOIN_BODY_LIMIT: usize = 4096;

/// How long an invite lasts unless asked otherwise, and the longest it may.
const DEFAULT_HOURS: u32 = 24;
const MAX_HOURS: u32 = 30 * 24;

static DESK: LazyLock<Arc<JoinDesk>> = LazyLock::new(|| {
    Arc::new(JoinDesk::new(
        PathBuf::from(FLEET_REGISTRY_PATH),
        PathBuf::from(FLEET_INVITE_PATH),
        PathBuf::from(STATION_KEY_FILE),
        ados_net::captive::AP_GATEWAY_IP,
        up_bssids,
        fleet_radio,
    ))
});

/// The BSSIDs of the hotspot radios that are up, in radio order.
fn up_bssids() -> Vec<String> {
    ados_net::managers::read_hotspot()
        .map(|status| status.radios)
        .unwrap_or_default()
        .into_iter()
        .filter(|radio| radio.up)
        .filter_map(|radio| radio.bssid)
        .collect()
}

/// What an admitted drone's long-range radio needs, read as it is asked for: a
/// bind may have changed the key since. `None` while this station has no key,
/// or holds one it cannot give a drone.
fn fleet_radio(drone: &FleetSlot) -> Option<JoinRadio> {
    let held = match fleet_key::in_use() {
        Ok(Ok(held)) => held?,
        Ok(Err(NoDroneHalf)) => {
            tracing::warn!("fleet_join_without_radio_key: its drone half is not here");
            return None;
        }
        Err(e) => {
            tracing::warn!(error = %e, "fleet_join_without_radio_key: it cannot be read");
            return None;
        }
    };
    let config = ados_protocol::paths::config_path();
    let wfb = ados_config::schema::load_slice::<WfbConfig>(&config, CONFIG_POINTER).ok()?;
    // Before the answer leaves: from here on a drone may run on this key.
    if let Err(e) =
        ados_protocol::first_drone::drone_found_in(&ados_link_model::keys::wfb_key_dir())
    {
        tracing::warn!(error = %e, "fleet_key_note_remove_failed");
    }
    let groups = RadioGroupsDoc::read_fresh(&ados_protocol::paths::run_dir(), SystemTime::now());
    let channel = channel_for(drone, groups.as_ref(), wfb.rendezvous_channel());
    let setup = JoinRadio::new(&held.drone, wfb.fleet_id, channel);
    Some(setup.with_relay_secret(drone.relay_secret.clone()))
}

/// The radio channel `drone` is served on: its group's, or this station's own
/// `home` while it runs one. `None` while the receive plane does not say, and
/// while the drone is between two groups: it knows better then.
fn channel_for(drone: &FleetSlot, groups: Option<&RadioGroupsDoc>, home: u8) -> Option<u8> {
    let groups = groups?;
    let open = |m: &GroupMove| m.slot == drone.slot && m.state != MoveState::Returned;
    if groups.moves.iter().any(open) {
        return None;
    }
    if !groups.several() {
        return Some(home);
    }
    // The first group serves the drones of one that does not run.
    groups
        .channel_of(Some(drone.group_id()))
        .or_else(|| groups.channel_of(None))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Run `work` on the desk off the reactor: it reads and fsyncs files.
async fn at_desk<T: Send + 'static>(
    desk: &Arc<JoinDesk>,
    work: impl FnOnce(&JoinDesk) -> T + Send + 'static,
) -> T {
    let desk = Arc::clone(desk);
    tokio::task::spawn_blocking(move || work(&desk))
        .await
        .expect("the join desk does not panic")
}

fn store_failed(what: &'static str, e: std::io::Error) -> Response {
    tracing::error!(error = %e, what, "fleet_store_failed");
    coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        "E_FLEET_PERSIST_FAILED",
        format!("The ground station could not save {what}."),
    )
}

/// End the hotspot's first-boot trust when this station holds a drone.
pub(crate) async fn guard_hotspot() {
    if let Err(e) = at_desk(&DESK, JoinDesk::guard_hotspot).await {
        tracing::error!(error = %e, "fleet_hotspot_guard_failed");
    }
}

/// The addresses of a connection, as the edge stamped them.
fn ends(
    peer: Option<Extension<PeerAddr>>,
    local: Option<Extension<LocalAddr>>,
) -> (Option<IpAddr>, Option<IpAddr>) {
    (
        peer.map(|Extension(PeerAddr(addr))| addr.ip()),
        local.map(|Extension(LocalAddr(addr))| addr.ip()),
    )
}

/// `GET /api/v1/ground-station/fleet/join`: what the caller's join has to be
/// sealed under.
pub async fn get_join(
    peer: Option<Extension<PeerAddr>>,
    local: Option<Extension<LocalAddr>>,
) -> Reply<JoinChallenge> {
    let (peer, local) = ends(peer, local);
    challenge_at(&DESK, peer, local)
}

/// [`get_join`] at `desk`.
// The error arm is the finished error response; boxing it would only allocate.
#[allow(clippy::result_large_err)]
pub fn challenge_at(
    desk: &JoinDesk,
    peer: Option<IpAddr>,
    local: Option<IpAddr>,
) -> Reply<JoinChallenge> {
    desk.challenge(peer, local, now_ms())
        .map(Json)
        .map_err(IntoResponse::into_response)
}

/// `POST /api/v1/ground-station/fleet/join`: the sealed answer, with the status
/// of what is in it.
pub async fn post_join(
    State(state): State<AppState>,
    peer: Option<Extension<PeerAddr>>,
    local: Option<Extension<LocalAddr>>,
    body: Result<Json<SealedJoin>, JsonRejection>,
) -> Reply<SealedAnswer> {
    let (peer, local) = ends(peer, local);
    let links = state.lan_links.clone();
    let live = move |id: &str| links.is_live(id);
    join_at(&DESK, peer, local, live, may_fly, body).await
}

/// Whether `device_id` is heard on the radio and not known to be disarmed. The
/// receive plane is asked besides this service's own view, which is empty for a
/// moment after it starts.
fn may_fly(device_id: &str) -> bool {
    let sidecar = ados_protocol::paths::run_dir().join(LINKED_PEERS_SIDECAR);
    let heard = fleet_control().heard_on_radio(device_id)
        || fresh_linked_peer_rows_in(&sidecar, now_unix_secs())
            .iter()
            .any(|peer| peer.device_id == device_id);
    let armed = member_view(device_id).and_then(|member| member.armed);
    armed == Some(true) || (heard && armed != Some(false))
}

/// [`post_join`] at `desk`. `live` and `may_fly` as in [`JoinDesk::answer`].
pub async fn join_at(
    desk: &Arc<JoinDesk>,
    peer: Option<IpAddr>,
    local: Option<IpAddr>,
    live: impl Fn(&str) -> bool + Send + 'static,
    may_fly: impl Fn(&str) -> bool + Send + 'static,
    body: Result<Json<SealedJoin>, JsonRejection>,
) -> Reply<SealedAnswer> {
    let Ok(Json(message)) = body else {
        return Err(Refusal::Field("body").into_response());
    };
    let answered = at_desk(desk, move |desk| {
        desk.answer(peer, local, &message, &live, &may_fly, now_ms())
    })
    .await;
    match answered {
        Ok((StatusCode::OK, answer)) => Ok(Json(answer)),
        Ok((status, answer)) => Err((status, Json(answer)).into_response()),
        Err(refusal) => Err(refusal.into_response()),
    }
}

/// The `POST /fleet/invite` body.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InviteRequest {
    /// How long the join file admits new drones; 24 when absent, at most 720.
    #[serde(default)]
    pub hours: Option<u32>,
    /// How many new drones it admits; 24 when absent, which is also the most.
    #[serde(default)]
    pub max_uses: Option<u8>,
}

/// `POST /api/v1/ground-station/fleet/invite`: the join file, answered once.
pub async fn post_invite(
    State(state): State<AppState>,
    body: Option<Json<InviteRequest>>,
) -> Reply<JoinFile> {
    let Json(body) = body.unwrap_or_default();
    let hours = body.hours.unwrap_or(DEFAULT_HOURS);
    let max_uses = body.max_uses.unwrap_or(MAX_USES);
    if !(1..=MAX_HOURS).contains(&hours) || !(1..=MAX_USES).contains(&max_uses) {
        return Err(coded(
            StatusCode::BAD_REQUEST,
            "E_INVITE_LIMITS",
            format!("An invite lasts 1 to {MAX_HOURS} hours and admits 1 to {MAX_USES} drones."),
        ));
    }
    let configured = ados_control_core::config::PairingConfig::cached(&state.pairing_paths.config);
    let gs_device_id =
        ados_protocol::identity::device_id(Some(configured.agent.device_id.as_str()));
    let file = at_desk(&DESK, move |desk| {
        let hotspot = hotspot_facts(gs_device_id)?;
        desk.mint(hotspot, hours, max_uses, now_ms())
            .map_err(|e| store_failed("the invite", e))
    })
    .await?;
    tracing::info!(
        expires_at = file.expires_at,
        max_uses,
        "fleet_invite_minted"
    );
    Ok(Json(file))
}

/// What the running hotspot broadcasts, or why no drone could join it.
fn hotspot_facts(gs_device_id: String) -> Result<HotspotFacts, Response> {
    let not_ready = |why: String| coded(StatusCode::CONFLICT, "E_HOTSPOT_NOT_READY", why);
    let hotspot = ados_net::managers::read_hotspot()
        .filter(|status| status.radios.iter().any(|radio| radio.up))
        .ok_or_else(|| {
            not_ready("The hotspot is not running. Turn it on before inviting drones.".into())
        })?;
    let psk = std::fs::read_to_string(ados_net::paths::AP_PASSPHRASE_PATH)
        .map_err(|e| not_ready(format!("The hotspot's passphrase cannot be read: {e}")))?;
    let country = ados_config::hotspot::ap_country().map_err(not_ready)?;
    Ok(HotspotFacts {
        ssid: hotspot.ssid,
        psk: psk.trim_end_matches(['\r', '\n']).to_string(),
        country,
        gs_device_id,
    })
}

/// `GET /api/v1/ground-station/fleet/invite`: the live invite without its
/// secrets.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct InviteView {
    /// Whether it still admits a new drone.
    pub active: bool,
    /// Unix seconds; `null` without an invite.
    pub expires_at: Option<u64>,
    /// The drones that used it, oldest first.
    pub joined: Vec<JoinedView>,
    pub max_uses: u8,
    pub uses: u8,
}

/// One drone that used the invite.
#[derive(Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct JoinedView {
    pub at_ms: u64,
    pub device_id: String,
    pub name: String,
    pub slot: u8,
}

fn invite_view(invite: Option<Invite>, now_ms: u64) -> InviteView {
    let Some(invite) = invite else {
        return InviteView {
            active: false,
            expires_at: None,
            joined: Vec::new(),
            max_uses: 0,
            uses: 0,
        };
    };
    InviteView {
        active: invite.active(now_ms),
        expires_at: Some(invite.expires_at),
        max_uses: invite.max_uses,
        uses: u8::try_from(invite.uses()).unwrap_or(u8::MAX),
        joined: invite
            .joined
            .into_iter()
            .map(|j| JoinedView {
                at_ms: j.at_ms,
                device_id: j.device_id,
                name: j.name,
                slot: j.slot,
            })
            .collect(),
    }
}

/// `GET /api/v1/ground-station/fleet/invite`.
pub async fn get_invite() -> Json<InviteView> {
    let invite = at_desk(&DESK, |desk| Invite::load(desk.invite_path())).await;
    Json(invite_view(invite, now_ms()))
}

/// `DELETE /api/v1/ground-station/fleet/invite`.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct InviteRevoked {
    /// `false` when there was no invite.
    pub revoked: bool,
}

/// `DELETE /api/v1/ground-station/fleet/invite`: the join file stops working.
/// Drones that already joined stay.
pub async fn delete_invite() -> Reply<InviteRevoked> {
    at_desk(&DESK, |desk| {
        let _write = fleet_registry_write();
        match std::fs::remove_file(desk.invite_path()) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(store_failed("the invite", e)),
        }
    })
    .await
    .map(|revoked| Json(InviteRevoked { revoked }))
}

/// The `PUT /fleet/members/{device_id}` body.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberRename {
    /// 1 to 48 characters on one line.
    pub name: String,
}

/// `PUT /api/v1/ground-station/fleet/members/{device_id}`: the renamed drone.
pub async fn put_member(
    Path(device_id): Path<String>,
    Json(body): Json<MemberRename>,
) -> Reply<FleetMember> {
    let name = desk::clean_name(&body.name).ok_or_else(|| {
        coded(
            StatusCode::BAD_REQUEST,
            "E_NAME_INVALID",
            "A name is 1 to 48 characters on one line.",
        )
    })?;
    at_desk(&DESK, move |desk| {
        if !rename(desk, &device_id, name).map_err(|e| store_failed("the name", e))? {
            return Err(unknown_drone(&device_id));
        }
        member_view(&device_id).ok_or_else(|| unknown_drone(&device_id))
    })
    .await
    .map(Json)
}

/// Name `device_id`. Whether it is registered.
fn rename(desk: &JoinDesk, device_id: &str, name: String) -> std::io::Result<bool> {
    let _write = fleet_registry_write();
    let mut registry = FleetRegistry::load(desk.registry_path());
    let Some(entry) = registry.entry_mut(device_id) else {
        return Ok(false);
    };
    entry.name = Some(name);
    registry.persist(desk.registry_path())?;
    Ok(true)
}
