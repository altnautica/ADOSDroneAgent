//! Tell each drone the fleet address (fleet id and slot) its ground station holds for it.
//!
//! The ground station allocates a slot at pair time and returns it in the pair
//! response — to the CALLER. Nothing ever carried it to the aircraft, so a
//! drone learned its own fleet address only if an operator typed it in or the
//! cloud pushed a config. That gap is why the fleet bench has to seed
//! `video.wfb.fleet_slot` by hand, and it blocks anything that wants a stable
//! per-drone identity derived from the slot.
//!
//! ## Why this can be delivered at all
//!
//! The slot names the drone's own `link_id`, so at first glance telling a drone
//! its slot over the radio is circular: reach it on the lane its slot defines,
//! to tell it which lane to use.
//!
//! It is not circular, because the two directions are addressed differently.
//! The drone's DOWNLINK is slot-addressed — that is what keeps N drones off
//! each other's decoder. The UPLINK is not: `ados_radio::process::aux_rx_args`
//! points every drone's aux receiver at the GROUND STATION's `link_id`
//! (`link_id(fleet_id, SLOT_GROUND)`), so one uplink transmission reaches the
//! whole fleet and the addressee travels in the record. That is the same
//! property the link-feedback lane relies on.
//!
//! So a drone on the wrong slot still hears the ground station. It is
//! reachable precisely when it most needs correcting. A drone with no slot at
//! all would not be (its radio refuses slot 0 and stays parked), which is why
//! a bind that issues none gives it the first slot, the one every ground
//! receives on; see `gs_fleet_enroll`. A delivered slot takes effect when the
//! drone's radio restarts onto it, which waits for the vehicle to disarm
//! (`radio_fleet_apply`).
//!
//! A drone on the wrong FLEET does not hear its ground's uplink, and an
//! auto-paired drone is on the default fleet whatever fleet its ground is on
//! (the bind carries no fleet id). So the ground's fleet id travels with the
//! slot, as one address the drone writes and restarts onto together, and a
//! ground off the default fleet offers it on a provisional uplink keyed to the
//! default fleet's ground `link_id` as well, to a drone it hears waiting there
//! and to no other ([`uplinks`]).
//!
//! ## Shape
//!
//! A reconciler, not a one-shot at pair time. A one-shot loses the race with a
//! drone that is rebooting, powered off, or out of range when its slot is
//! issued, and leaves it silently wrong until someone notices. This states the
//! desired slot repeatedly and cheaply, and goes idle the moment the fleet
//! agrees.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ados_groundlink::FleetSlot;
use ados_link_model::relay_offer::{self, SecretStanding};
use ados_protocol::aux_rpc::RpcMethod;
use ados_protocol::aux_rpc_proxy::{AuxRpcProxy, RpcResponseOwned};
use ados_protocol::relay_ticket::{RelayTicketError, RelayTicketIssuer, RequestBinding};
use serde_json::json;

pub mod uplinks;
pub use uplinks::Uplinks;
use uplinks::{call_on_lanes, LaneRequest};
mod reconcile;
pub use reconcile::{run_slot_reconciler, SlotReconciler};

/// How often the ground station restates the fleet's slot assignments.
///
/// Slow, because a slot changes only at pair time. This exists to catch a drone that was
/// unreachable when its slot was issued, which is a per-boot event, not a
/// per-second one.
pub const SLOT_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

/// The drone-side config write. `PUT /api/config` is relay-reachable and
/// validates its own key/value, so this carries no new drone-side surface.
const DRONE_CONFIG_PATH: &[u8] = b"/api/config";

/// The config key holding a node's fleet slot.
const FLEET_SLOT_KEY: &str = "video.wfb.fleet_slot";

/// The drone-side route that accepts the per-pair relay secret.
///
/// A dedicated route rather than a config key: a credential written into the
/// config file is a credential displayed by every surface that renders config
/// and written by every path that logs it.
const DRONE_RELAY_SECRET_PATH: &[u8] = b"/api/relay/peer-secret";

/// One drone that should be told the secret its ground station issued it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretDelivery {
    pub device_id: String,
    pub secret: String,
}

/// Which drones still need their relay secret.
///
/// Pure, like [`decide_tick`] beside it. `acknowledged` holds the device ids
/// that have already confirmed the secret this ground station holds for them, so
/// the steady state is silent -- a reconciler that restates a credential on
/// every tick forever is a standing airtime cost and a standing exposure.
///
/// A registry entry with no secret is skipped rather than treated as an empty
/// one. Those exist: the field is optional so an older registry loads, and such
/// an entry is issued a secret the next time it is allocated, not here.
pub fn decide_secret_tick(
    slots: &[FleetSlot],
    acknowledged: &std::collections::BTreeSet<String>,
) -> Vec<SecretDelivery> {
    slots
        .iter()
        .filter(|s| !acknowledged.contains(&s.device_id))
        .filter_map(|s| {
            s.relay_secret.as_ref().map(|secret| SecretDelivery {
                device_id: s.device_id.clone(),
                secret: secret.clone(),
            })
        })
        .collect()
}

/// One drone that should be told its address: the ground's fleet id and the
/// slot its registry issued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotAssignment {
    pub device_id: String,
    pub fleet_id: u16,
    pub slot: u8,
}

/// Which drones still need telling, by a ground on `fleet_id`.
///
/// Pure over its inputs so the decision is testable without a registry file or
/// a radio. `confirmed` maps device id to the `(fleet_id, slot)` that drone
/// has acknowledged; a drone missing from it, or acknowledging another
/// address (another slot, or this ground's previous fleet id), is restated.
pub fn decide_tick(
    slots: &[FleetSlot],
    fleet_id: u16,
    confirmed: &BTreeMap<String, (u16, u8)>,
) -> Vec<SlotAssignment> {
    slots
        .iter()
        .filter(|s| confirmed.get(&s.device_id) != Some(&(fleet_id, s.slot)))
        .map(|s| SlotAssignment {
            device_id: s.device_id.clone(),
            fleet_id,
            slot: s.slot,
        })
        .collect()
}

/// Send one drone its address, on every lane in `lanes` at once (see
/// [`uplinks`]). The slot write carries the fleet id beside it, so the drone
/// writes both halves together and restarts onto them once. Returns `Ok` only
/// on a 2xx, so a drone that answered with an error is retried rather than
/// recorded as agreeing.
pub async fn deliver(
    lanes: Vec<Arc<AuxRpcProxy>>,
    slots: &[FleetSlot],
    assignment: &SlotAssignment,
) -> Result<(), String> {
    let body = json!({
        "key": FLEET_SLOT_KEY,
        "value": assignment.slot,
        "fleet_id": assignment.fleet_id,
    })
    .to_string();
    let Some(ticket) = mint_ticket(
        slots,
        &assignment.device_id,
        RpcMethod::Put,
        DRONE_CONFIG_PATH,
        body.as_bytes(),
    ) else {
        return Err("no relay secret on file for this drone".to_string());
    };
    let request = LaneRequest {
        device_id: assignment.device_id.clone(),
        method: RpcMethod::Put,
        path: DRONE_CONFIG_PATH,
        content_type: b"application/json",
        ticket: ticket.into_bytes(),
        body: body.into_bytes(),
    };
    match call_on_lanes(lanes, request).await?.status {
        status if (200..300).contains(&status) => Ok(()),
        status => Err(format!("drone answered HTTP {status}")),
    }
}

/// What a delivered secret offer settled.
#[derive(Debug, PartialEq, Eq)]
pub enum SecretOutcome {
    /// The drone took it, or already held this one.
    Held,
    /// The drone holds a DIFFERENT secret: it is paired to another ground
    /// station, or was and never unpaired. Retrying cannot fix it, so it is
    /// settled (reported once) rather than re-offered every tick.
    Conflict,
}

/// Map the drone's answer to an offer. Any other status is a transient refusal
/// the next tick retries.
fn secret_outcome(status: u16) -> Result<SecretOutcome, String> {
    match status {
        200..=299 => Ok(SecretOutcome::Held),
        409 => Ok(SecretOutcome::Conflict),
        other => Err(format!("drone answered HTTP {other}")),
    }
}

/// What a drone says when asked, with a ticket, whether it holds its secret.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    /// It checked the ticket: it holds this station's secret.
    Held,
    /// It holds none, and names the key to seal one to.
    None { key: String },
    /// It holds another secret, so the ticket did not verify.
    Conflict,
}

/// Read the answer to [`ask_secret`]. A ticket refused for its times says
/// nothing about the secret; the next tick asks again.
fn asked(answer: &RpcResponseOwned) -> Result<Asked, String> {
    if answer.status == 200 {
        let standing: SecretStanding = serde_json::from_slice(&answer.body)
            .map_err(|_| "the drone's answer makes no sense".to_string())?;
        return Ok(if standing.held {
            Asked::Held
        } else {
            Asked::None { key: standing.key }
        });
    }
    let refusal: serde_json::Value = serde_json::from_slice(&answer.body).unwrap_or_default();
    if answer.status == 401 && refusal["reason"] == RelayTicketError::BadSignature.reason() {
        return Ok(Asked::Conflict);
    }
    Err(format!("drone answered HTTP {}", answer.status))
}

/// Mint a relay ticket for one request to `device_id`, from the secret `slots`
/// holds for it, bound to the request's method, path (with query) and body.
///
/// Every ground-station-to-drone call except the secret offer itself goes
/// out with one: the drone refuses any relayed request that does not carry a
/// ticket bound to it. `slots` is the registry snapshot the caller is already
/// working from, so a fan-out across the fleet reads the registry once rather
/// than per call.
///
/// `None` when the snapshot holds no secret for that drone: there is nothing
/// to sign with, and the caller refuses rather than sending a request the
/// drone would refuse anyway.
pub fn mint_ticket(
    slots: &[FleetSlot],
    device_id: &str,
    method: RpcMethod,
    path: &[u8],
    body: &[u8],
) -> Option<String> {
    let path = std::str::from_utf8(path).ok()?;
    mint_bound_ticket(
        slots,
        device_id,
        &RequestBinding::new(method.as_http_method(), path, body),
    )
}

/// As [`mint_ticket`], for any binding (the config tunnel binds its op rather
/// than an HTTP request).
pub fn mint_bound_ticket(
    slots: &[FleetSlot],
    device_id: &str,
    binding: &RequestBinding<'_>,
) -> Option<String> {
    let secret = slots
        .iter()
        .find(|s| s.device_id == device_id)
        .and_then(|s| s.relay_secret.as_deref())?;
    RelayTicketIssuer::from_secret(secret.as_bytes()).mint(device_id, binding, now_unix_secs())
}

/// Where the relay secret this ground station issued a drone stands, as last
/// learned by the slot reconciler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelaySecretState {
    /// Not yet confirmed by the drone (off, out of range, or not yet offered).
    Pending,
    /// The drone holds this ground station's secret.
    Held,
    /// The drone holds a different secret: it was paired to another ground
    /// station and never unpaired. Relayed calls to it cannot succeed until it
    /// is unpaired on the drone itself.
    Conflict,
}

/// The reconciler's latest knowledge per device id.
static RELAY_SECRET_STATES: std::sync::LazyLock<
    std::sync::Mutex<BTreeMap<String, RelaySecretState>>,
> = std::sync::LazyLock::new(Default::default);

/// Where `device_id`'s relay secret stands. A drone the reconciler has not
/// heard from is [`RelaySecretState::Pending`].
pub fn relay_secret_state(device_id: &str) -> RelaySecretState {
    RELAY_SECRET_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(device_id)
        .copied()
        .unwrap_or(RelaySecretState::Pending)
}

fn record_relay_secret_state(device_id: &str, state: RelaySecretState) {
    RELAY_SECRET_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(device_id.to_string(), state);
}

fn forget_departed_relay_secret_states(present: &std::collections::BTreeSet<&str>) {
    RELAY_SECRET_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|device_id, _| present.contains(device_id.as_str()));
}

/// Wall-clock unix seconds. The drone checks the ticket's expiry against its own
/// wall clock, so the stamp has to come from the same kind of clock.
fn now_unix_secs() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Make sure one drone holds the relay secret its ground station issued it, on
/// every lane in `lanes` at once (see [`uplinks`]).
///
/// The drone is asked first, with a ticket made from the secret. One that holds
/// it says so, and nothing secret goes on the air: that is every drone after a
/// restart of this service. Only one that holds none is offered it, sealed to the
/// key it names, since the whole fleet hears the offer
/// ([`ados_link_model::relay_offer`]). The offer has no ticket, necessarily: the
/// drone cannot verify one until it holds the secret. It is bounded by the
/// drone's own first-write-wins rule.
pub async fn deliver_secret(
    lanes: Vec<Arc<AuxRpcProxy>>,
    slots: &[FleetSlot],
    delivery: &SecretDelivery,
) -> Result<SecretOutcome, String> {
    let device_id = delivery.device_id.as_str();
    let request = |method, ticket: Vec<u8>, body: Vec<u8>| LaneRequest {
        device_id: device_id.to_string(),
        method,
        path: DRONE_RELAY_SECRET_PATH,
        content_type: b"",
        ticket,
        body,
    };
    let ticket = mint_ticket(
        slots,
        device_id,
        RpcMethod::Get,
        DRONE_RELAY_SECRET_PATH,
        b"",
    )
    .ok_or("no relay secret on file for this drone")?;
    let ask = request(RpcMethod::Get, ticket.into_bytes(), Vec::new());
    let key = match asked(&call_on_lanes(lanes.clone(), ask).await?)? {
        Asked::Held => return Ok(SecretOutcome::Held),
        Asked::Conflict => return Ok(SecretOutcome::Conflict),
        Asked::None { key } => key,
    };
    let sealed = relay_offer::seal(&key, device_id, &delivery.secret).map_err(|e| e.to_string())?;
    let body = serde_json::to_vec(&sealed).map_err(|e| e.to_string())?;
    let offer = request(RpcMethod::Post, Vec::new(), body);
    secret_outcome(call_on_lanes(lanes, offer).await?.status)
}

/// This ground station's own fleet id, as its radio reads it from
/// `config_path`. `None` when the radio would refuse it (the reserved 0, or a
/// config that will not load): that ground's radio is parked, and every drone
/// would refuse an address on it.
pub(crate) fn ground_fleet_id(config_path: &std::path::Path) -> Option<u16> {
    let config = ados_config::schema::effective(config_path).ok()?;
    let fleet_id = config
        .pointer("/video/wfb/fleet_id")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())?;
    (fleet_id != 0).then_some(fleet_id)
}

/// The fleet registry's current slots, read fresh. Never cached:
/// `ados-groundlink` owns the writes and a drone can pair at any moment, so a
/// cached copy is stale the instant it matters.
pub(crate) fn registered_slots() -> Vec<FleetSlot> {
    ados_groundlink::FleetRegistry::load(std::path::Path::new(ados_groundlink::FLEET_REGISTRY_PATH))
        .slots()
        .cloned()
        .collect()
}

#[cfg(any(test, feature = "test-util"))]
pub mod test_drone;

#[cfg(test)]
mod tests;
