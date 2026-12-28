//! Dashboard-access PIN routes: `/api/dashboard/pin/{status,verify,set,clear}`.
//!
//! An agent's own web dashboard, reached from off-box (a phone/laptop on the
//! LAN pasting `http://<node-ip>:8080`), has no `X-ADOS-Key`. Instead of a
//! raw-key prompt, the dashboard shows a branded PIN splash: a returning
//! visitor ENTERS the PIN, and a correct PIN mints a scoped
//! [`ados_protocol::dashboard_session`] token the browser then sends on every
//! `/api/*` call (the front accepts it alongside `X-ADOS-Key`). The first PIN is
//! set by the key holder or on the device once the node is paired, and by the
//! first visitor on the device's own networks while it is not.
//!
//! Auth posture per route (the edge public-exempts status/verify/set so an
//! off-box paired browser can reach them; clear stays behind the normal gate):
//!
//! - **status** — public read of `{pin_set, locked, locked_until, scope}`
//!   (booleans, no secret) so the splash picks set-vs-enter. `scope` is `node`
//!   when every caller is locked, `peer` when only this caller is.
//! - **verify** — public login: rate-limited per caller at the edge, plus a
//!   per-caller lockout ladder and a node-wide failure budget in the store. A
//!   correct PIN returns a session; a spent budget answers `423`.
//! - **set** — public at the edge, AUTHORIZED IN THE HANDLER: on-box OR a valid
//!   `X-ADOS-Key` OR a valid current session OR a matching `current_pin`, OR —
//!   only while the node is UNPAIRED and no PIN is set yet — trust-on-first-use
//!   from a first-boot lifeline or the operator's own LAN. A paired node's first
//!   PIN is set by whoever holds its key (Mission Control) or on the device.
//!   Anything else is `403`.
//! - **clear** — NOT public: the normal gate already admits only on-box or a
//!   valid credential (the GCS holds the key), which is exactly reset's audience.

use std::sync::LazyLock;

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use ados_protocol::dashboard_session::DashboardSession;
use ados_protocol::logd::emitter::IngestEmitter;
use ados_protocol::logd::{Fields, Level, Value as FieldValue};
use ados_protocol::pairing_posture::{CallerClass, Pairing};

use ados_control_core::dashboard_pin::{
    PeerKey, PinStatus, VerifyOutcome, DASHBOARD_SESSION_HEADER,
};
use ados_control_core::routes::detail;
use ados_control_core::serve::{PeerAddr, PeerKeyHint};
use ados_control_core::state::AppState;

/// The lockout key for this request's caller: the edge's keying hint when it
/// stamped one (a tunnelled caller's forwarded address), else its address on
/// the TCP edge, or the local operator on the Unix socket.
fn peer_key(peer: Option<Extension<PeerAddr>>, hint: Option<Extension<PeerKeyHint>>) -> PeerKey {
    if let Some(Extension(PeerKeyHint(key))) = hint {
        return key;
    }
    PeerKey::of(peer.map(|Extension(PeerAddr(addr))| addr.ip()))
}

/// The `423` every caller gets while the node-wide budget is spent.
fn node_locked(locked_until: f64, now: f64) -> Response {
    let retry_after_s = (locked_until - now).max(0.0).ceil() as u64;
    (
        StatusCode::LOCKED,
        Json(json!({
            "error": "E_PIN_LOCKED",
            "scope": "node",
            "retry_after_s": retry_after_s,
        })),
    )
        .into_response()
}

/// The logging-store emitter for PIN events, started on first use (inside the
/// runtime, as the shipper task needs).
static EMITTER: LazyLock<IngestEmitter> = LazyLock::new(|| IngestEmitter::new("ados-control"));

/// Record the node-wide lock in the logging store (once, as it engages).
fn record_node_lock(locked_until: f64) {
    let mut detail = Fields::new();
    detail.insert("locked_until".to_string(), FieldValue::from(locked_until));
    EMITTER.emit_event("dashboard_pin.global_lock", Level::Warn, detail);
    tracing::warn!(locked_until, "dashboard_pin.global_lock");
}

/// Whose lockout a locked PIN status describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PinLockScope {
    /// Every caller is locked out.
    Node,
    /// Only this caller is locked out.
    Peer,
}

/// `GET /api/dashboard/pin/status`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DashboardPinStatus {
    pub pin_set: bool,
    pub locked: bool,
    /// The lockout expiry (unix seconds) while locked; null otherwise so the
    /// client does not render a stale countdown.
    pub locked_until: Option<f64>,
    /// Null while unlocked.
    pub scope: Option<PinLockScope>,
}

/// `GET /api/dashboard/pin/status` → `{pin_set, locked, locked_until|null,
/// scope|null}`. Public — reveals only booleans so the splash can pick
/// set-vs-enter.
pub async fn get_pin_status(
    State(state): State<AppState>,
    peer: Option<Extension<PeerAddr>>,
    hint: Option<Extension<PeerKeyHint>>,
) -> Json<DashboardPinStatus> {
    let PinStatus {
        pin_set,
        locked,
        locked_until,
        node_locked,
    } = state
        .dashboard_pin
        .status(peer_key(peer, hint), now_unix_seconds());
    Json(DashboardPinStatus {
        pin_set,
        locked,
        locked_until: locked.then_some(locked_until),
        scope: locked.then_some(if node_locked {
            PinLockScope::Node
        } else {
            PinLockScope::Peer
        }),
    })
}

/// The `POST /api/dashboard/pin/verify` body.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct VerifyRequest {
    pub pin: String,
}

/// A dashboard session minted by a correct PIN or a PIN set.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PinSession {
    /// Always true.
    pub ok: bool,
    /// The token the browser sends as the dashboard-session header.
    pub session: String,
    /// Unix seconds.
    pub expires_at: i64,
}

/// `POST /api/dashboard/pin/clear` on success.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PinCleared {
    /// Always true.
    pub ok: bool,
}

/// `POST /api/dashboard/pin/verify` — enter the PIN. On success returns a session
/// token; on a wrong PIN a `401` with the remaining-attempt countdown; while
/// this caller is locked a `429` with the lockout expiry; while the whole node
/// is locked a `423` with `scope: "node"`.
#[allow(clippy::result_large_err)]
pub async fn verify_pin(
    State(state): State<AppState>,
    peer: Option<Extension<PeerAddr>>,
    hint: Option<Extension<PeerKeyHint>>,
    Json(req): Json<VerifyRequest>,
) -> Result<Json<PinSession>, Response> {
    let now = now_unix_seconds();
    match state
        .dashboard_pin
        .verify_pin(peer_key(peer, hint), &req.pin, now)
    {
        VerifyOutcome::Ok => session_response(&state),
        VerifyOutcome::Wrong { remaining_attempts } => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "remaining_attempts": remaining_attempts })),
        )
            .into_response()),
        VerifyOutcome::Locked { locked_until } => Err((
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "ok": false, "locked_until": locked_until })),
        )
            .into_response()),
        VerifyOutcome::NodeLocked {
            locked_until,
            engaged,
        } => {
            if engaged {
                record_node_lock(locked_until);
            }
            Err(node_locked(locked_until, now))
        }
        VerifyOutcome::NotSet => Err(detail(StatusCode::CONFLICT, "No dashboard PIN is set")),
    }
}

/// The `POST /api/dashboard/pin/set` body. `current_pin` is only consulted for a
/// CHANGE (a PIN is already set and the caller has no other authorization).
#[derive(Deserialize, schemars::JsonSchema)]
pub struct SetRequest {
    pub pin: String,
    #[serde(default)]
    pub current_pin: Option<String>,
}

/// `POST /api/dashboard/pin/set` — set or change the PIN. See the module note for
/// the handler-side authorization set. On success returns a fresh session (so the
/// setter is immediately unlocked).
#[allow(clippy::result_large_err)]
pub async fn set_pin(
    State(state): State<AppState>,
    caller: Option<Extension<CallerClass>>,
    peer: Option<Extension<PeerAddr>>,
    hint: Option<Extension<PeerKeyHint>>,
    headers: HeaderMap,
    Json(req): Json<SetRequest>,
) -> Result<Json<PinSession>, Response> {
    let peer = peer_key(peer, hint);
    let now = now_unix_seconds();
    let pairing = state.pairing.current();
    // The caller class the edge computed (the Unix edge stamps on-box). A
    // request that somehow carries none is treated as remote.
    let caller = caller.map_or(CallerClass::Remote, |Extension(c)| c);

    // A valid credential (the pairing key the GCS holds, or the configured key).
    let key_valid = state
        .pairing
        .credential_valid(header(&headers, "x-ados-key").as_deref());
    // A valid current dashboard session (a browser already unlocked).
    let session_valid = header(&headers, DASHBOARD_SESSION_HEADER)
        .map(|t| state.dashboard_pin.session_valid_for(&pairing, &t))
        .unwrap_or(false);
    let pin_set = state.dashboard_pin.is_set();

    // Who may claim an UNSET PIN without a credential — trust-on-first-use.
    //
    // `/api/dashboard/pin/set` is a public path, and a dashboard session is
    // accepted everywhere the pairing key is, so whoever sets the first PIN
    // holds the node's data plane. On a PAIRED node that credential already
    // exists — the pairing key — so the first PIN is set by its holder or on
    // the device, never by presence on a network. On an UNPAIRED node there is
    // no key yet, and the first PIN may be claimed from the device's own
    // networks: a first-boot lifeline or the operator LAN. A network the
    // fleet's drones join is neither, on the ground station or on a drone that
    // waits to join: anyone there could take the PIN. A remote caller —
    // including an internet request tunnelled in on loopback — never qualifies.
    let tofu_claimant = !pin_set
        && pairing == Pairing::Unpaired
        && matches!(caller, CallerClass::Lifeline | CallerClass::OperatorLan);

    // Then the current-PIN change path, short-circuited so a wrong
    // `current_pin` is only consulted when nothing else authorized — it
    // counts as a failed attempt against the lockout ladder.
    let mut node_lock = None;
    let authorized = caller == CallerClass::OnBox
        || key_valid
        || session_valid
        || tofu_claimant
        || req
            .current_pin
            .as_deref()
            .map(|cp| match state.dashboard_pin.verify_pin(peer, cp, now) {
                VerifyOutcome::Ok => true,
                VerifyOutcome::NodeLocked {
                    locked_until,
                    engaged,
                } => {
                    if engaged {
                        record_node_lock(locked_until);
                    }
                    node_lock = Some(locked_until);
                    false
                }
                _ => false,
            })
            .unwrap_or(false);

    if !authorized {
        if let Some(locked_until) = node_lock {
            return Err(node_locked(locked_until, now));
        }
        // Different refusals, because they need different operator actions.
        if !pin_set {
            tracing::warn!(?caller, "dashboard_pin_first_set_refused");
            return Err(match pairing {
                Pairing::Paired(_) => detail(
                    StatusCode::FORBIDDEN,
                    "This device is paired. Set the dashboard PIN from Mission Control or on the device itself.",
                ),
                Pairing::Unpaired if caller == CallerClass::FleetHotspot => detail(
                    StatusCode::FORBIDDEN,
                    "Drones use this network, so the first dashboard PIN cannot be set from it. Open http://localhost:8080 on the device itself.",
                ),
                Pairing::Unpaired => detail(
                    StatusCode::FORBIDDEN,
                    "Set the dashboard PIN from the device itself or from its own network.",
                ),
                Pairing::Unreadable => detail(StatusCode::SERVICE_UNAVAILABLE, "The pairing state on this device is unreadable. Unpair it on the device itself to recover."),
            });
        }
        return Err(detail(
            StatusCode::FORBIDDEN,
            "A dashboard PIN is already set. Enter the current PIN, or reset it from Mission Control or on the device.",
        ));
    }

    match state.dashboard_pin.set_pin(&req.pin, now) {
        Ok(()) => session_response(&state),
        Err(ados_control_core::dashboard_pin::PinError::InvalidPin) => Err(detail(
            StatusCode::BAD_REQUEST,
            "PIN must be 4 to 12 digits",
        )),
        Err(e) => {
            tracing::error!(error = %e, "dashboard PIN set failed");
            Err(detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to set dashboard PIN",
            ))
        }
    }
}

/// `POST /api/dashboard/pin/clear` — reset the PIN. Gated by the normal edge auth
/// (on-box or a valid credential), so only an authorized caller reaches this.
/// Rotating the salt on the next set revokes every live session; until then the
/// dashboard re-enters the trust-on-first-use flow.
#[allow(clippy::result_large_err)]
pub async fn clear_pin(State(state): State<AppState>) -> Result<Json<PinCleared>, Response> {
    match state.dashboard_pin.clear() {
        Ok(()) => Ok(Json(PinCleared { ok: true })),
        Err(e) => {
            tracing::error!(error = %e, "dashboard PIN clear failed");
            Err(detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reset dashboard PIN",
            ))
        }
    }
}

/// Mint a session under the current pairing key + the (just-written) salt and
/// return `{ok, session, expires_at}`. When unpaired the data plane is open so
/// the session is never verified; minting under the empty-key issuer keeps the
/// response shape valid without special-casing it (mirrors the ws-ticket mint).
#[allow(clippy::result_large_err)]
fn session_response(state: &AppState) -> Result<Json<PinSession>, Response> {
    let api_key = match state.pairing.current() {
        Pairing::Paired(k) => k,
        Pairing::Unpaired => String::new(),
        // A session minted now would verify against no issuer.
        Pairing::Unreadable => {
            return Err(detail(StatusCode::SERVICE_UNAVAILABLE, "The pairing state on this device is unreadable. Unpair it on the device itself to recover."))
        }
    };
    match state.dashboard_pin.mint_session(&api_key) {
        Some(DashboardSession { token, expires_at }) => Ok(Json(PinSession {
            ok: true,
            session: token,
            expires_at,
        })),
        // The salt is present immediately after a successful set/verify, so this
        // is a should-not-happen guard rather than an expected path.
        None => Err(detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to mint dashboard session",
        )),
    }
}

/// A header value as an owned `String`, `None` when absent or non-UTF-8.
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Wall-clock unix seconds (fractional), matching the pairing writers' stamp.
fn now_unix_seconds() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
