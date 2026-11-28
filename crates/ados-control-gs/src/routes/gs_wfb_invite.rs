//! Ground-station phone invites: an operator-approved, sealed hand-off of the
//! fleet's WFB material to a phone that runs its own radio.
//!
//! A phone generates an X25519 keypair and posts its public half
//! (`POST .../wfb/invite`). The invite sits pending, showing the phone's
//! fingerprint, until an operator approves or rejects it on a ground-station
//! surface. Approval seals the bundle to the phone's key under a fresh
//! ephemeral key (the mesh-invite construction from
//! [`ados_groundlink::pairing::crypto`], context
//! `"ados/wfb/phone-invite/v1" || invite_id`); the phone fetches it exactly once
//! (`GET .../wfb/invite/{id}`), after which it is gone.
//!
//! The bundle (version 2) carries the fleet's `rx.key`, the DERIVED hop HMAC
//! key (never the raw shared key file), the link layout, and the ground role
//! ([`ground_role`]): relay secrets, system ids, this box's transmit
//! parameters, and the uplink key the phone's handover requests are
//! authenticated with. The material is not receive-only: wfb-ng's key pair
//! also authenticates frames, so an approved phone is trusted by the fleet as
//! fully as the ground station itself, and may take the uplink from it.
//! Approve only a phone you own.
//!
//! Every route is ground-station only (404 `E_PROFILE_MISMATCH` elsewhere) and
//! listed in [`crate::auth::RELAY_FORBIDDEN_PATHS`], so no relayed request can
//! mint, approve or collect an invite. State is in memory: a restart drops every
//! invite, which costs the phone one retry and leaves nothing on disk.
//!
//! State machine, per invite: `pending` → `approved` (sealed) → fetched (gone);
//! `pending` → `rejected`; `pending`/`approved` past their window → expired.
//! A terminal invite answers its fetch with 403 (rejected) or 410 (fetched or
//! expired) for a while before it is forgotten.

use std::path::PathBuf;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::wire::Reply;
use sha2::{Digest, Sha256};

use ados_groundlink::pairing::{seal_to_peer, SealedToPeer};

mod ground_role;
mod store;

pub use ground_role::{GroundDrone, GroundRole};
pub use store::FetchOutcome;
pub use store::InviteError;
pub use store::InviteStore;
use store::*;
pub use store::{InviteCreated, PendingInvite, PendingInvites};

/// How long a pending invite waits for the operator, and how long an approved
/// bundle waits for the phone to collect it.
pub const INVITE_TTL_MS: i64 = 120_000;

/// At most this many invites may be pending at once.
pub const MAX_PENDING: usize = 4;

/// How long a terminal invite keeps answering its fetch (403 / 410) before it is
/// forgotten and reads as not found.
const TOMBSTONE_MS: i64 = 600_000;

/// The fixed prefix of the sealing context; the invite id follows it directly.
pub const PHONE_INVITE_CONTEXT: &[u8] = b"ados/wfb/phone-invite/v1";

/// The longest operator-visible label kept, in characters.
const LABEL_MAX_CHARS: usize = 64;

/// The radio's channel width the phone receives on.
const BANDWIDTH_MHZ: u8 = 20;

/// The bundle version: 2 adds the ground role.
pub const BUNDLE_VERSION: u8 = 2;

// ---------------------------------------------------------------------------
// Bundle material.
// ---------------------------------------------------------------------------

/// What the ground station hands an approved phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteMaterial {
    /// The fleet's 64-byte wfb-ng receive key.
    pub rx_key: Vec<u8>,
    /// The derived hop/presence HMAC key (never the raw shared key file).
    pub hop_key: [u8; 32],
    pub fleet_id: u16,
    /// `(slot, device_id)` for every registered drone.
    pub slots: Vec<(u8, String)>,
    pub channel: u8,
    pub rendezvous_channel: u8,
    pub mcs: u8,
    pub video_fec: (u8, u8),
    pub aux_fec: (u8, u8),
    pub ground: GroundRole,
}

/// The sealing context for one invite.
pub fn invite_context(invite_id: &str) -> Vec<u8> {
    let mut ctx = PHONE_INVITE_CONTEXT.to_vec();
    ctx.extend_from_slice(invite_id.as_bytes());
    ctx
}

/// The plaintext bundle the phone opens.
pub fn bundle_plaintext(m: &InviteMaterial) -> Vec<u8> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let slots: Vec<Value> = m
        .slots
        .iter()
        .map(|(slot, device_id)| json!({"slot": slot, "device_id": device_id}))
        .collect();
    let body = json!({
        "v": BUNDLE_VERSION,
        "rx_key_b64": b64.encode(&m.rx_key),
        "hop_key_b64": b64.encode(m.hop_key),
        "fleet_id": m.fleet_id,
        "slots": slots,
        "channel": m.channel,
        "rendezvous_channel": m.rendezvous_channel,
        "bandwidth_mhz": BANDWIDTH_MHZ,
        "mcs": m.mcs,
        "video_fec": {"k": m.video_fec.0, "n": m.video_fec.1},
        "aux_fec": {"k": m.aux_fec.0, "n": m.aux_fec.1},
        "ports": {"video": 0, "control": 1, "aux_down": 2},
        "ground": m.ground.to_json(),
    });
    serde_json::to_vec(&body).expect("a json! value always serializes")
}

/// The phone fingerprint an operator compares against the phone's screen: the
/// first 8 bytes of SHA-256 over the raw public key, uppercase hex in four
/// dash-separated groups.
pub fn phone_fingerprint(phone_pub: &[u8; 32]) -> String {
    let digest = Sha256::digest(phone_pub);
    let hex = hex::encode_upper(&digest[..8]);
    format!(
        "{}-{}-{}-{}",
        &hex[0..4],
        &hex[4..8],
        &hex[8..12],
        &hex[12..16]
    )
}

/// Why the receive material could not be read.
#[derive(Debug, PartialEq, Eq)]
pub enum MaterialError {
    /// No whole `rx.key`: the ground station has no fleet key to share.
    NotPaired,
    /// The shared key file exists but is unreadable, so no hop key can be
    /// derived without downgrading to the public cold-start constant.
    HopKeyUnavailable,
}

/// The GS rx-side key file, honouring `ADOS_WFB_KEY_DIR` like the pair routes.
fn rx_key_path() -> PathBuf {
    std::env::var("ADOS_WFB_KEY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/ados/wfb"))
        .join("rx.key")
}

/// Read the live material: `rx.key`, the derived hop key, the fleet registry,
/// the radio config and this box's identity. `box_lan_address` is the address
/// the phone reached this box on; `uplink_key` is the key just issued to it.
fn load_material(
    box_lan_address: Option<String>,
    uplink_key: [u8; 32],
) -> Result<InviteMaterial, MaterialError> {
    let rx_key = std::fs::read(rx_key_path()).map_err(|_| MaterialError::NotPaired)?;
    if rx_key.len() != 64 {
        return Err(MaterialError::NotPaired);
    }
    let shared = ados_radio::paths::load_shared_key();
    let hop_key = ados_radio::hop::pair_key_for(&shared).ok_or(MaterialError::HopKeyUnavailable)?;
    let cfg = ados_radio::config::WfbConfig::load_from(&ados_protocol::paths::config_path());
    let registry = crate::routes::gs_wfb_pair::load_registry();
    let slots = registry
        .slots()
        .map(|s| (s.slot, s.device_id.clone()))
        .collect();
    let agent = ados_control_core::config::PairingConfig::load().agent;
    Ok(InviteMaterial {
        rx_key,
        hop_key,
        fleet_id: cfg.fleet_id,
        slots,
        channel: cfg.channel,
        rendezvous_channel: cfg.rendezvous_channel(),
        mcs: cfg.mcs_index,
        video_fec: (cfg.fec_k, cfg.fec_n),
        aux_fec: (cfg.aux_fec_k, cfg.aux_fec_n),
        ground: GroundRole {
            box_device_id: agent.device_id,
            box_name: agent.name,
            box_lan_address,
            mcs_index: cfg.mcs_index,
            aux_tx_port: cfg.aux_tx_port,
            tx_power_dbm: cfg.tx_power_dbm,
            reg_domain: cfg.reg_domain.clone(),
            dfs_allowed: cfg.dfs_allowed,
            drones: ground_role::drones_of(&registry),
            uplink_key,
        },
    })
}

// ---------------------------------------------------------------------------
// HTTP mapping.
// ---------------------------------------------------------------------------

fn error_response(err: InviteError) -> Response {
    match err {
        InviteError::PhonePubInvalid => ados_control_core::routes::error::coded(
            StatusCode::BAD_REQUEST,
            "E_PHONE_PUB_INVALID",
            "phone_pub_b64 must be a base64 32-byte X25519 public key",
        ),
        InviteError::TooManyPending => ados_control_core::routes::error::coded(
            StatusCode::TOO_MANY_REQUESTS,
            "E_INVITE_LIMIT",
            "too many invites are already waiting for approval",
        ),
        InviteError::NotFound => ados_control_core::routes::error::coded(
            StatusCode::NOT_FOUND,
            "E_INVITE_NOT_FOUND",
            "no such invite",
        ),
        InviteError::NotPending => ados_control_core::routes::error::coded(
            StatusCode::CONFLICT,
            "E_INVITE_NOT_PENDING",
            "the invite has already been decided",
        ),
        InviteError::Expired => ados_control_core::routes::error::coded(
            StatusCode::GONE,
            "E_INVITE_EXPIRED",
            "the invite has expired",
        ),
        InviteError::Material(MaterialError::NotPaired) => ados_control_core::routes::error::coded(
            StatusCode::CONFLICT,
            "E_GS_NOT_PAIRED",
            "this ground station holds no fleet receive key",
        ),
        InviteError::Material(MaterialError::HopKeyUnavailable) => {
            ados_control_core::routes::error::coded(
                StatusCode::SERVICE_UNAVAILABLE,
                "E_HOP_KEY_UNAVAILABLE",
                "the shared key file is unreadable",
            )
        }
        InviteError::SealFailed => ados_control_core::routes::error::coded(
            StatusCode::BAD_REQUEST,
            "E_PHONE_PUB_INVALID",
            "the bundle cannot be sealed to this phone key",
        ),
        InviteError::UplinkKeyStore => ados_control_core::routes::error::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_UPLINK_KEY_STORE",
            "the phone's uplink key could not be stored",
        ),
    }
}

/// `GET /wfb/invite/{id}`: the invite's state (`pending` at 202, `rejected`
/// at 403, `expired` at 410), and once approved (200, served once) the
/// ground-role bundle sealed to the phone's key.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct InviteFetch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ciphertext_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gs_eph_pub_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce_b64: Option<String>,
    pub state: &'static str,
}

impl InviteFetch {
    const fn state(state: &'static str) -> Self {
        Self {
            ciphertext_b64: None,
            gs_eph_pub_b64: None,
            nonce_b64: None,
            state,
        }
    }
}

fn fetch_response(outcome: FetchOutcome) -> (StatusCode, Json<InviteFetch>) {
    let b64 = base64::engine::general_purpose::STANDARD;
    match outcome {
        FetchOutcome::Pending => (StatusCode::ACCEPTED, Json(InviteFetch::state("pending"))),
        FetchOutcome::Sealed(sealed) => (
            StatusCode::OK,
            Json(InviteFetch {
                ciphertext_b64: Some(b64.encode(&sealed.ciphertext)),
                gs_eph_pub_b64: Some(b64.encode(sealed.eph_pub)),
                nonce_b64: Some(b64.encode(sealed.nonce)),
                state: "approved",
            }),
        ),
        FetchOutcome::Rejected => (StatusCode::FORBIDDEN, Json(InviteFetch::state("rejected"))),
        FetchOutcome::Expired => (StatusCode::GONE, Json(InviteFetch::state("expired"))),
    }
}

/// `POST /wfb/invite/{id}/approve` and `/reject`: the decided invite.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct InviteDecision {
    pub invite_id: String,
    /// `approved` or `rejected`.
    pub state: &'static str,
}

fn new_invite_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS RNG for invite id");
    hex::encode(bytes)
}

fn now_ms() -> i64 {
    ados_groundlink::pairing::crypto::now_ms()
}

/// `POST .../wfb/invite` body.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CreateInviteRequest {
    pub phone_pub_b64: String,
    #[serde(default)]
    pub label: Option<String>,
}

// The handlers below are split into a gate-taking core (`*_with`) so the profile
// gate and the store are testable without the process config or the global.

fn create_with(
    store: &mut InviteStore,
    req: &CreateInviteRequest,
    invite_id: String,
    rx_key_present: bool,
    now_ms: i64,
) -> Result<(StatusCode, Json<store::InviteCreated>), Response> {
    if !rx_key_present {
        return Err(error_response(InviteError::Material(
            MaterialError::NotPaired,
        )));
    }
    store
        .create(&req.phone_pub_b64, req.label.as_deref(), invite_id, now_ms)
        .map(|body| (StatusCode::CREATED, Json(body)))
        .map_err(error_response)
}

fn list_with(store: &mut InviteStore, now_ms: i64) -> Json<store::PendingInvites> {
    Json(store.list_pending(now_ms))
}

fn approve_with(
    store: &mut InviteStore,
    id: &str,
    material: impl FnOnce() -> Result<InviteMaterial, MaterialError>,
    issue: impl FnOnce(&PendingPhone) -> std::io::Result<()>,
    now_ms: i64,
) -> Reply<InviteDecision> {
    store
        .approve(id, material(), issue, now_ms)
        .map(|()| {
            Json(InviteDecision {
                invite_id: id.to_owned(),
                state: "approved",
            })
        })
        .map_err(error_response)
}

/// The approval's `issue`: keep `uplink_key`, the key sealed into the phone's
/// bundle, against the phone's key in the approved-phone store at `path`.
fn keep_uplink_key(
    path: &std::path::Path,
    uplink_key: [u8; 32],
    now_ms: i64,
) -> impl FnOnce(&PendingPhone) -> std::io::Result<()> + '_ {
    use crate::routes::ground_station_uplink::phones;
    move |phone| {
        let b64 = base64::engine::general_purpose::STANDARD;
        phones::remember(
            path,
            phones::ApprovedPhone {
                phone_pub_b64: b64.encode(phone.phone_pub),
                fingerprint: phone.fingerprint.clone(),
                label: phone.label.clone(),
                uplink_key_b64: b64.encode(uplink_key),
                approved_at_ms: now_ms,
            },
        )
    }
}

fn reject_with(store: &mut InviteStore, id: &str, now_ms: i64) -> Reply<InviteDecision> {
    store
        .reject(id, now_ms)
        .map(|()| {
            Json(InviteDecision {
                invite_id: id.to_owned(),
                state: "rejected",
            })
        })
        .map_err(error_response)
}

fn fetch_with(
    store: &mut InviteStore,
    id: &str,
    now_ms: i64,
) -> Result<(StatusCode, Json<InviteFetch>), Response> {
    store
        .fetch(id, now_ms)
        .map(fetch_response)
        .map_err(error_response)
}

/// `POST /api/v1/ground-station/wfb/invite` →
/// `201 {invite_id, phone_fingerprint, expires_at_ms}`. The address the phone
/// reached this box on rides the ground-role bundle as the box's LAN address.
pub async fn post_invite(
    local: Option<axum::Extension<ados_control_core::serve::LocalAddr>>,
    Json(req): Json<CreateInviteRequest>,
) -> Result<(StatusCode, Json<InviteCreated>), Response> {
    let rx_key_present = std::fs::metadata(rx_key_path())
        .map(|m| m.len() == 64)
        .unwrap_or(false);
    let invite_id = new_invite_id();
    let mut store = STORE.lock();
    let resp = create_with(
        &mut store,
        &req,
        invite_id.clone(),
        rx_key_present,
        now_ms(),
    );
    if let Some(axum::Extension(ados_control_core::serve::LocalAddr(addr))) = local {
        store.note_box_addr(&invite_id, addr.ip().to_string());
    }
    resp
}

/// `GET /api/v1/ground-station/wfb/invite` → `{pending:[…]}`.
pub async fn list_invites() -> Json<PendingInvites> {
    list_with(&mut STORE.lock(), now_ms())
}

/// `POST /api/v1/ground-station/wfb/invite/{id}/approve`.
///
/// Issues the phone a fresh uplink key. The material that carries it is read
/// outside the store's lock, since it touches the disk. The key is stored
/// against the phone's key inside the approval, under that lock, after the
/// bundle sealed and before the invite reads approved: a phone never holds a
/// key this box does not know, and a second approval of the same invite finds
/// it decided and stores nothing.
pub async fn approve_invite(Path(id): Path<String>) -> Reply<InviteDecision> {
    use crate::routes::ground_station_uplink::phones;
    let phone = STORE
        .lock()
        .pending_phone(&id, now_ms())
        .map_err(error_response)?;
    let uplink_key = phones::new_uplink_key();
    let material = load_material(phone.box_addr, uplink_key);
    let phones_path = phones::phones_path();
    let now = now_ms();
    approve_with(
        &mut STORE.lock(),
        &id,
        || material,
        keep_uplink_key(&phones_path, uplink_key, now),
        now,
    )
}

/// `POST /api/v1/ground-station/wfb/invite/{id}/reject`.
pub async fn reject_invite(Path(id): Path<String>) -> Reply<InviteDecision> {
    reject_with(&mut STORE.lock(), &id, now_ms())
}

/// `GET /api/v1/ground-station/wfb/invite/{id}` → 202 pending | 200 sealed
/// bundle (once) | 403 rejected | 410 expired.
pub async fn get_invite(
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<InviteFetch>), Response> {
    fetch_with(&mut STORE.lock(), &id, now_ms())
}

#[cfg(test)]
mod tests;
