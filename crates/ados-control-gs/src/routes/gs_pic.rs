//! Ground-station pilot-in-command (PIC) routes.
//!
//! The live arbiter read plus the four operator writes that drive it on a
//! ground station:
//!
//! - **`GET /api/v1/ground-station/pic`** — the live arbiter state
//!   (`{state, claimed_by, claimed_since, claim_counter, primary_gamepad_id}`),
//!   read through the same control socket the writes use. `503
//!   E_PIC_ARBITER_UNAVAILABLE` when the arbiter cannot be reached — never a
//!   fabricated `unclaimed`, which would read as "nobody has the sticks".
//! - **`POST /api/v1/ground-station/pic/claim`** — claim PIC for a client. The
//!   body is `{"client_id", "confirm_token"?, "force"?}`; the route returns the
//!   arbiter outcome dict (`{claimed, claimed_by, claim_counter, ...}` on success,
//!   `{claimed:false, error, current_pic, needs_confirm:true, status:409}` on a
//!   soft-reject) at HTTP 200 throughout (the soft-reject rides in the 200 body,
//!   never as a `409`/`400` status).
//! - **`POST /api/v1/ground-station/pic/release`** — release PIC held by a
//!   client; returns `{released, previous_pic}` or `{released:false, error,
//!   current_pic, status:403}`, HTTP 200 throughout.
//! - **`POST /api/v1/ground-station/pic/confirm-token`** — mint a takeover
//!   confirm token; returns `{token, ttl_seconds}` (ttl is always 2).
//! - **`POST /api/v1/ground-station/pic/heartbeat`** — refresh the PIC session;
//!   returns the heartbeat ok dict (HTTP 200) or `410 E_PIC_NO_ACTIVE_CLAIM`
//!   when the caller does not hold PIC.
//!
//! ## Why these forward to the PIC control socket (the single arbiter owner)
//!
//! The PIC arbiter is in-process state with a single owner: the `ados-pic`
//! daemon, which holds the one `PicArbiter` instance and serves it over the
//! control socket at `/run/ados/pic.sock`. The daemon also fans PIC transition
//! events to subscribers (the `/pic/events` WebSocket, the display
//! layer) over that same socket and mirrors each transition to the
//! `/run/ados/pic-state.json` sidecar. So this front MUST NOT spin its own
//! arbiter (that would split-brain the state the WS + display read) — it forwards
//! each write to the daemon's socket with one newline-terminated JSON request,
//! reads one newline-terminated JSON reply, and translates the reply back into
//! the route body. The ops are `get_state` / `claim` / `release` /
//! `confirm_token` / `heartbeat`, the same ops the daemon's dispatch implements.
//!
//! The socket reply carries a richer shape than the route body (a transport
//! `ok` flag plus a `mode` discriminant on claim, an `ok_heartbeat` flag on
//! heartbeat); each handler maps that reply to the byte-exact arbiter dict.
//!
//! ## Degrade posture (the daemon socket is the only path)
//!
//! The front has no in-process arbiter, so an unreachable / non-replying socket
//! degrades to the `500 E_PIC_*_FAILED` error-object body for the writes, and
//! to `503 E_PIC_ARBITER_UNAVAILABLE` for the read. The write is never silently
//! dropped and the read never substitutes a plausible state for an absent one.
//!
//! ## The profile gate
//!
//! Like every ground-station route, this first gates on the resolved profile
//! being a ground station and returns
//! `404 {"detail":{"error":{"code":"E_PROFILE_MISMATCH"}}}` on a drone.

use ados_protocol::commands::PicCommand;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use ados_control_core::state::AppState;

mod token_heartbeat;

pub use token_heartbeat::post_pic_confirm_token;
pub use token_heartbeat::post_pic_heartbeat;
pub use token_heartbeat::PicConfirmTokenRequest;
pub use token_heartbeat::PicHeartbeatRequest;
#[cfg(all(test, unix))]
use token_heartbeat::*;

// ---------------------------------------------------------------------------
// Profile gate: ground-station profile only.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The PIC control socket seam.
// ---------------------------------------------------------------------------

/// The `ados-pic` daemon's control socket (`/run/ados/pic.sock`), which applies
/// the `claim` / `release` / `confirm_token` / `heartbeat` ops through the single
/// `PicArbiter` instance the daemon owns.
fn pic_sock() -> std::path::PathBuf {
    ados_protocol::paths::run_path("pic")
}

/// The outcome of a PIC control-socket round-trip: the parsed reply object, or
/// the unavailable case (socket unreachable / no reply / unparseable).
enum PicReply {
    /// A parsed JSON-object reply from the daemon.
    Obj(Map<String, Value>),
    /// The socket was unreachable / did not reply / replied unparseably: the
    /// `500 E_PIC_*_FAILED` arm.
    Unavailable,
}

/// Send one newline-terminated JSON request to the PIC control socket and read
/// one newline-terminated JSON reply. An unreachable socket / a read error / an
/// unparseable or non-object reply all yield [`PicReply::Unavailable`] so the
/// caller can take the front's no-arbiter `500` posture. The read is bounded so a
/// runaway reply cannot exhaust memory.
async fn pic_request(request: &(impl serde::Serialize + ?Sized)) -> PicReply {
    pic_request_at(&pic_sock(), request).await
}

/// The path-injectable core of [`pic_request`]: round-trip against an explicit
/// control-socket path. Threaded so a test drives the socket seam against a
/// tempdir without mutating the process-global `ADOS_RUN_DIR`.
async fn pic_request_at(
    sock: &std::path::Path,
    request: &(impl serde::Serialize + ?Sized),
) -> PicReply {
    match ados_control_core::ipc::cmd::roundtrip_object(
        sock,
        request,
        ados_control_core::ipc::cmd::QUICK,
    )
    .await
    {
        // A transport-level `ok:false` (a malformed-request / unknown-op error
        // from the daemon's dispatch) is not a normal arbiter outcome; treat it as
        // the unavailable arm so the route surfaces the 500 rather than a partial
        // body. The arbiter outcomes always carry `ok:true`.
        Ok(m) if m.get("ok") == Some(&Value::Bool(false)) => PicReply::Unavailable,
        Ok(m) => PicReply::Obj(m),
        Err(_) => PicReply::Unavailable,
    }
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/pic
// ---------------------------------------------------------------------------

/// The PIC arbiter's live state fields, in `PicArbiter.get_state`'s insertion
/// order, matching the daemon's `get_state` reply, which carries exactly
/// these plus the transport `ok` flag.
const PIC_STATE_FIELDS: [&str; 5] = [
    "state",
    "claimed_by",
    "claimed_since",
    "claim_counter",
    "primary_gamepad_id",
];

/// `GET /api/v1/ground-station/pic` → the live pilot-in-command arbiter state.
///
/// `404 E_PROFILE_MISMATCH` off a ground station. Otherwise forwards a
/// `get_state` op to the PIC control socket and returns the arbiter's own fields
/// (`state`, `claimed_by`, `claimed_since`, `claim_counter`,
/// `primary_gamepad_id`) with the transport `ok` dropped. An unreachable /
/// non-replying socket is `503 E_PIC_ARBITER_UNAVAILABLE` — "we cannot see the
/// arbiter", which is a different fact from "nobody holds PIC".
///
/// ## Why this reads the socket and never answers from a default
///
/// This route used to return a hardcoded `{"state":"unclaimed", ...}`, justified
/// by there being "no in-process arbiter and no on-disk PIC state to read". Both
/// halves of that are false in this very crate: `ados-pic` owns the single
/// arbiter on `/run/ados/pic.sock` (the four writes above already reach it) and
/// mirrors every transition to the `pic-state` sidecar, which
/// `ados-crsf`'s channel packer and the router's injector gate already read to
/// decide who has stick authority.
///
/// So an operator polling this endpoint while another client held PIC was told
/// "no pilot in command" — while the router was refusing their injection on the
/// basis of the real holder. Taking over on that reading is a mid-flight control
/// conflict, which is why an unreadable arbiter degrades to a 503 the GCS can
/// render as unknown rather than to a value that reads as safe.
pub async fn get_pic_state(State(_state): State<AppState>) -> crate::routes::wire::Reply<PicState> {
    match pic_request(&PicCommand::GetState {}).await {
        PicReply::Obj(reply) => Ok(Json(pic_state_body(&reply))),
        PicReply::Unavailable => Err(ados_control_core::routes::error::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "E_PIC_ARBITER_UNAVAILABLE",
            "PIC control socket unavailable",
        )),
    }
}

/// `GET /pic`: the arbiter's state fields as `ados-pic` reports them, each
/// `null` when the arbiter did not report it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PicState {
    pub claim_counter: Value,
    pub claimed_by: Value,
    pub claimed_since: Value,
    pub primary_gamepad_id: Value,
    pub state: Value,
}

/// Project the daemon's `get_state` reply to the arbiter dict: the five state
/// fields, transport `ok` dropped. A field the reply omits is carried as an
/// explicit `null` rather than dropped from the object, so a consumer reads
/// "the arbiter did not report this" instead of inferring a value from a missing
/// key.
fn pic_state_body(reply: &Map<String, Value>) -> PicState {
    let field = |key: &str| reply.get(key).cloned().unwrap_or(Value::Null);
    PicState {
        claim_counter: field(PIC_STATE_FIELDS[3]),
        claimed_by: field(PIC_STATE_FIELDS[1]),
        claimed_since: field(PIC_STATE_FIELDS[2]),
        primary_gamepad_id: field(PIC_STATE_FIELDS[4]),
        state: field(PIC_STATE_FIELDS[0]),
    }
}

// ---------------------------------------------------------------------------
// POST /api/v1/ground-station/pic/claim
// ---------------------------------------------------------------------------

/// The `pic/claim` request body: a required `client_id`, an optional `confirm_token`, and an
/// optional `force` flag (defaulting false).
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PicClaimRequest {
    pub client_id: String,
    #[serde(default)]
    pub confirm_token: Option<String>,
    #[serde(default)]
    pub force: Option<bool>,
}

/// `POST /api/v1/ground-station/pic/claim` → the arbiter outcome dict at HTTP 200.
///
/// `404 E_PROFILE_MISMATCH` off a ground station. Otherwise forwards a `claim` op
/// to the PIC control socket and translates the reply to the exact arbiter
/// dict: a fresh / idempotent / forced / transferred grant, or the soft-reject
/// (`{claimed:false, error, current_pic, needs_confirm:true, status:409}`) — all
/// at HTTP 200 (the soft-reject is never a 409/400 status). An unreachable socket →
/// `500 E_PIC_CLAIM_FAILED`.
pub async fn post_pic_claim(
    State(state): State<AppState>,
    Json(req): Json<PicClaimRequest>,
) -> crate::routes::wire::Reply<PicClaim> {
    let request = PicCommand::Claim {
        client_id: Some(req.client_id),
        confirm_token: req.confirm_token,
        force: Some(req.force.unwrap_or(false)),
    };
    match pic_request(&request).await {
        PicReply::Obj(reply) if has_outcome(&reply, "claimed") => {
            let mut body = claim_body(&reply);
            if body.claimed {
                body.injector_ticket = injector_ticket(&state, body.claimed_by.as_ref());
            }
            Ok(Json(body))
        }
        PicReply::Obj(_) => Err(ados_control_core::routes::error::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_PIC_CLAIM_FAILED",
            "the PIC arbiter reply carried no claim outcome",
        )),
        PicReply::Unavailable => Err(ados_control_core::routes::error::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_PIC_CLAIM_FAILED",
            "PIC control socket unavailable",
        )),
    }
}

/// `POST /pic/claim`: the arbiter's outcome, always at HTTP 200. A grant
/// carries `claimed_by`, `claim_counter`, the per-mode flag (`idempotent`,
/// `forced` with `previous_pic`, or `transferred_from`) and the RC-lane
/// `injector_ticket`; a soft reject carries `error`, `current_pic`,
/// `needs_confirm` and `status`. The holder fields pass through from the
/// arbiter.
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct PicClaim {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_counter: Option<Value>,
    pub claimed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_pic: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forced: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotent: Option<bool>,
    /// The RC-lane attestation for the holder; absent on an unpaired node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub injector_ticket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_confirm: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_pic: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transferred_from: Option<Value>,
}

/// Whether an arbiter reply carries its outcome flag as a boolean. A reply
/// without one decided nothing, so it must not be read as a refusal (another
/// pilot holds PIC) or as a grant.
fn has_outcome(reply: &Map<String, Value>, flag: &str) -> bool {
    reply.get(flag).is_some_and(Value::is_boolean)
}

/// Translate the daemon's `claim` reply into the arbiter body clients parse.
///
/// The socket reply carries a transport `ok` flag plus a `mode` discriminant on a
/// grant; the arbiter body drops both and instead carries the
/// per-outcome flag (`idempotent` / `forced` / `transferred_from`). The
/// soft-reject reply (`claimed:false`) maps to the arbiter's reject dict verbatim
/// minus the transport `ok`. The field order is
/// `claimed`, `claimed_by`, `claim_counter`, then the per-mode field; or
/// `claimed`, `error`, `current_pic`, `needs_confirm`, `status` for the reject.
fn claim_body(reply: &Map<String, Value>) -> PicClaim {
    let field = |key: &str| Some(reply.get(key).cloned().unwrap_or(Value::Null));
    let claimed = reply
        .get("claimed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !claimed {
        // The soft-reject (already_claimed / invalid_confirm_token): the arbiter
        // dict is the reply minus the transport `ok`.
        return PicClaim {
            claimed: false,
            current_pic: field("current_pic"),
            error: field("error"),
            needs_confirm: Some(
                reply
                    .get("needs_confirm")
                    .cloned()
                    .unwrap_or(Value::Bool(true)),
            ),
            status: Some(reply.get("status").cloned().unwrap_or(json!(409))),
            ..PicClaim::default()
        };
    }

    let grant = PicClaim {
        claim_counter: Some(reply.get("claim_counter").cloned().unwrap_or(json!(0))),
        claimed: true,
        claimed_by: field("claimed_by"),
        ..PicClaim::default()
    };
    // An unknown mode degrades to the fresh shape (defensive; the daemon only
    // emits the four below on a grant).
    match reply.get("mode").and_then(Value::as_str).unwrap_or("fresh") {
        // A same-client re-claim carries the `idempotent: true` flag.
        "idempotent" => PicClaim {
            idempotent: Some(true),
            ..grant
        },
        // A force takeover carries `forced: true` + the previous holder.
        "forced" => PicClaim {
            forced: Some(true),
            previous_pic: field("previous_pic"),
            ..grant
        },
        // A confirm-token transfer carries the transfer source.
        "transferred" => PicClaim {
            transferred_from: field("transferred_from"),
            ..grant
        },
        _ => grant,
    }
}

// ---------------------------------------------------------------------------
// POST /api/v1/ground-station/pic/release
// ---------------------------------------------------------------------------

/// The `pic/release` request body: a required `client_id`.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PicReleaseRequest {
    pub client_id: String,
}

/// `POST /api/v1/ground-station/pic/release` → the release outcome dict at HTTP
/// 200.
///
/// `404 E_PROFILE_MISMATCH` off a ground station. Otherwise forwards a `release`
/// op and returns `{released:true, previous_pic}` on success or `{released:false,
/// error:"not_current_pic", current_pic, status:403}` when the caller does not
/// hold PIC — both at HTTP 200 (the arbiter dict as-is). An unreachable socket
/// → `500 E_PIC_RELEASE_FAILED`.
pub async fn post_pic_release(
    State(_state): State<AppState>,
    Json(req): Json<PicReleaseRequest>,
) -> crate::routes::wire::Reply<PicRelease> {
    let request = PicCommand::Release {
        client_id: Some(req.client_id),
    };
    match pic_request(&request).await {
        PicReply::Obj(reply) if has_outcome(&reply, "released") => Ok(Json(release_body(&reply))),
        PicReply::Obj(_) => Err(ados_control_core::routes::error::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_PIC_RELEASE_FAILED",
            "the PIC arbiter reply carried no release outcome",
        )),
        PicReply::Unavailable => Err(ados_control_core::routes::error::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_PIC_RELEASE_FAILED",
            "PIC control socket unavailable",
        )),
    }
}

/// `POST /pic/release`: the arbiter's outcome, always at HTTP 200: the
/// previous holder on a release, or the not-current-pic reject (`error`,
/// `current_pic`, `status`). The holder fields pass through from the arbiter.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PicRelease {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_pic: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_pic: Option<Value>,
    pub released: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Value>,
}

/// Translate the daemon's `release` reply into the arbiter body (drop the
/// transport `ok`). A `released:true` carries `previous_pic`; a `released:false`
/// carries the not-current-pic reject (`error`, `current_pic`, `status:403`).
fn release_body(reply: &Map<String, Value>) -> PicRelease {
    let field = |key: &str| Some(reply.get(key).cloned().unwrap_or(Value::Null));
    let released = reply
        .get("released")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if released {
        PicRelease {
            current_pic: None,
            error: None,
            previous_pic: field("previous_pic"),
            released: true,
            status: None,
        }
    } else {
        PicRelease {
            current_pic: field("current_pic"),
            error: field("error"),
            previous_pic: None,
            released: false,
            status: Some(reply.get("status").cloned().unwrap_or(json!(403))),
        }
    }
}

/// How long the injector attestation handed to the PIC holder lasts. It is
/// re-issued on every claim and heartbeat, so it only has to outlive the gap
/// between heartbeats.
const PIC_INJECTOR_TICKET_TTL_SECONDS: i64 = 120;

/// The RC-lane attestation for the client the arbiter confirms holds PIC
/// (`claimed_by`), added as `injector_ticket` to a successful claim or
/// heartbeat body.
///
/// This is the only place an attestation for a client id is minted, so the
/// RC injection route can no longer attest whatever name a request body
/// carries: a caller has to have been granted PIC under that name. On an
/// unpaired node there is no key to sign with and nothing is added.
fn injector_ticket(state: &AppState, claimed_by: Option<&Value>) -> Option<String> {
    let holder = claimed_by
        .and_then(Value::as_str)
        .filter(|h| !h.is_empty())?;
    ados_protocol::ws_ticket::mint_scoped_ticket(
        &state.pairing_paths.pairing_json,
        &ados_protocol::ws_ticket::crsf_inject_scope(holder),
        PIC_INJECTOR_TICKET_TTL_SECONDS,
    )
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
