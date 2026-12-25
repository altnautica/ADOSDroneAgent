//! Native WebSocket-ticket mint: `POST /api/_ws/ticket`.
//!
//! A browser cannot set `X-ADOS-Key` on a WebSocket handshake, so the GCS first
//! exchanges its pairing key (enforced by this surface's LAN-edge auth, since the
//! route is NOT in the public-exempt set) for a short-lived ticket and hands it to
//! `new WebSocket(url, ["ados-ws-ticket", <ticket>])`. The ticket is a
//! self-contained HMAC token keyed off the same `pairing.json` both daemons
//! read, so the native MAVLink-router WS proxy validates it with no shared
//! state — see [`ados_protocol::ws_ticket`].

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use ados_protocol::mcp_token::{scope_allows_class, ScopeClass};
use ados_protocol::pairing_posture::Pairing;
use ados_protocol::ws_ticket::{WsTicketIssuer, DEFAULT_TTL_SECONDS, MAX_TTL_SECONDS};

use crate::mcp::MCP_SCOPES_HEADER;
use crate::routes::detail;
use crate::state::AppState;

/// The ticket scope a `/api/v1/setup/cloudflare/logs` upgrade must carry.
pub const SCOPE_CLOUDFLARE_LOGS: &str = "setup.cloudflare_logs";

/// The ticket scope a `/api/v1/nav/stream` upgrade must carry.
pub const SCOPE_NAV_STREAM: &str = "nav.stream";

/// The ticket scope a `/api/v1/pilot/stream` upgrade must carry: operator
/// sticks and flight actions.
pub const SCOPE_PILOT_CONTROL: &str = "pilot.control";

/// The ticket scope the aircraft-setup step stream (`/api/v1/fc-setup/stream`)
/// must carry.
pub const SCOPE_FC_SETUP: &str = "fc.setup";

/// The scopes the agent will mint tickets for, each with the MCP scope class a
/// ticket holder gains. The agent is both issuer and validator; pinning the set
/// to the routes it knows about stops a stray client minting tickets for a scope
/// the agent never checks. Each entry must have a handler that verifies a ticket
/// for it (`gs.*` in the ground-station streams, the MAVLink-WS scope in the
/// router proxy, the vision + setup streams, the nav stream, the pilot and
/// aircraft-setup streams, the plugin install-job progress stream, a plugin's
/// HTTP passthrough).
///
/// The class is what a scoped MCP token must hold to mint the ticket: the
/// MAVLink WebSocket carries arbitrary commands to the flight controller, so its
/// ticket is flight-class; the others are read-only event streams.
const TICKET_SCOPES: [(&str, ScopeClass); 10] = [
    (SCOPE_CLOUDFLARE_LOGS, ScopeClass::Read),
    ("gs.pic_events", ScopeClass::Read),
    ("gs.mavlink_ws", ScopeClass::Flight),
    ("gs.uplink_events", ScopeClass::Read),
    ("gs.mesh_events", ScopeClass::Read),
    ("gs.button_events", ScopeClass::Read),
    ("vision.detections", ScopeClass::Read),
    (SCOPE_NAV_STREAM, ScopeClass::Read),
    // Operator sticks and flight actions. Never minted on an MCP token, whatever
    // its scopes (see `mint_refused_for_mcp`).
    (SCOPE_PILOT_CONTROL, ScopeClass::Flight),
    // The aircraft-setup step stream (read-only; the setup actions are REST).
    (SCOPE_FC_SETUP, ScopeClass::Read),
];

/// The plugin install-job progress scope is bound to one job:
/// `plugins.install_job:<job_id>`, so a ticket opens that job's stream and no
/// other. The LAN edge verifies it against the job id in the stream's path.
const INSTALL_JOB_SCOPE_PREFIX: &str = "plugins.install_job:";

/// A plugin HTTP passthrough scope is bound to one plugin:
/// `plugins.http:<plugin_id>` opens WebSockets under
/// `/api/plugins/<plugin_id>/x/` and no other plugin's.
const PLUGIN_HTTP_SCOPE_PREFIX: &str = "plugins.http:";

/// Whether `scope` is an install-job scope naming a job id the progress route
/// can serve: 1..=128 characters of `[A-Za-z0-9._-]`, the set the route's
/// sidecar name keeps. A `|` would also break the ticket's field layout.
fn install_job_scope_is_valid(scope: &str) -> bool {
    scope
        .strip_prefix(INSTALL_JOB_SCOPE_PREFIX)
        .is_some_and(|job_id| {
            (1..=128).contains(&job_id.len())
                && job_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// Whether `scope` is a passthrough scope naming a well-formed plugin id.
fn plugin_http_scope_is_valid(scope: &str) -> bool {
    scope
        .strip_prefix(PLUGIN_HTTP_SCOPE_PREFIX)
        .is_some_and(crate::plugin_sidecar::is_plugin_id)
}

/// The scope class a ticket for `scope` grants its holder, or `None` for a scope
/// the agent does not mint.
///
/// An install job's progress stream is read-only. A plugin's HTTP passthrough
/// WebSocket carries whatever the plugin's own API accepts, writes included,
/// so its ticket is admin-class: a read-only token must not be able to mint a
/// ticket that drives it.
fn ticket_scope_class(scope: &str) -> Option<ScopeClass> {
    TICKET_SCOPES
        .iter()
        .find(|(s, _)| *s == scope)
        .map(|(_, class)| *class)
        .or_else(|| install_job_scope_is_valid(scope).then_some(ScopeClass::Read))
        .or_else(|| plugin_http_scope_is_valid(scope).then_some(ScopeClass::Admin))
}

/// The ticket scope a WebSocket upgrade on a native `path` must carry, for the
/// routes whose scope names the path's own id: an install job's progress
/// stream (`/api/plugins/jobs/<job_id>`) and a plugin's HTTP passthrough
/// (`/api/plugins/<plugin_id>/x/...`). `None` for any other path, so a ticket
/// minted for one job or plugin opens nothing else.
pub(crate) fn path_bound_scope(path: &str) -> Option<String> {
    let mut segments = path.strip_prefix("/api/plugins/")?.split('/');
    let scope = match (segments.next(), segments.next(), segments.next()) {
        (Some("jobs"), Some(job_id), None) => format!("{INSTALL_JOB_SCOPE_PREFIX}{job_id}"),
        (Some(plugin_id), Some("x"), Some(_)) => format!("{PLUGIN_HTTP_SCOPE_PREFIX}{plugin_id}"),
        _ => return None,
    };
    ticket_scope_class(&scope).map(|_| scope)
}

/// The pilot stick stream flies the aircraft by hand; no automation token may
/// open it, so a request carrying MCP scopes is refused outright.
fn mint_refused_for_mcp(headers: &HeaderMap, scope: &str) -> bool {
    scope == SCOPE_PILOT_CONTROL && headers.contains_key(MCP_SCOPES_HEADER)
}

/// Whether the credential that reached this route may hold a ticket of `class`.
///
/// A request admitted on a scoped MCP token carries the token's granted groups
/// on the edge-stamped [`MCP_SCOPES_HEADER`] (the edge strips any client value
/// first). MCP scopes are flat, so an `admin` token does not imply `flight`:
/// the ticket is minted only when the token holds the class itself. With no
/// such header the caller authenticated with the pairing key, a dashboard
/// session or on-box access, all of which already reach every class. A header
/// that is present but unreadable is refused rather than ignored.
fn credential_allows(headers: &HeaderMap, class: ScopeClass) -> bool {
    let Some(raw) = headers.get(MCP_SCOPES_HEADER) else {
        return true;
    };
    let Ok(raw) = raw.to_str() else {
        return false;
    };
    let granted: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(str::to_string)
        .collect();
    scope_allows_class(class, &granted)
}

#[derive(Deserialize, JsonSchema)]
pub struct TicketRequest {
    pub scope: String,
    #[serde(default)]
    pub ttl_seconds: Option<i64>,
}

/// A minted ticket.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MintedTicket {
    pub ok: bool,
    pub ticket: String,
    pub scope: String,
    /// Unix seconds.
    pub expires_at: i64,
}

/// Mint a short-lived ticket for the named WebSocket scope. Authenticated by the
/// LAN-edge auth (`X-ADOS-Key` when paired); a scoped MCP token additionally
/// needs the ticket's scope class (see `credential_allows`), else `403`.
/// Returns the `{ok, ticket, scope, expires_at}` shape clients parse; an
/// unknown scope is a 400 carrying
/// `{"detail": {"error": {"code": "E_UNKNOWN_SCOPE", ...}}}`.
// The error arm is the finished error response, built once and returned to
// axum; boxing it would only add an allocation.
#[allow(clippy::result_large_err)]
pub async fn mint_ws_ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TicketRequest>,
) -> Result<Json<MintedTicket>, Response> {
    let Some(class) = ticket_scope_class(&req.scope) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": {
                    "error": {
                        "code": "E_UNKNOWN_SCOPE",
                        "message": format!(
                            "scope '{}' is not a known WebSocket route",
                            req.scope
                        ),
                    }
                }
            })),
        )
            .into_response());
    };
    if mint_refused_for_mcp(&headers, &req.scope) {
        tracing::warn!(scope = %req.scope, "ws_ticket_mcp_pilot_denied");
        return Err(detail(
            StatusCode::FORBIDDEN,
            "Manual flight control is not available to MCP tokens.",
        ));
    }
    if !credential_allows(&headers, class) {
        tracing::warn!(scope = %req.scope, "ws_ticket_mcp_scope_denied");
        return Err(detail(
            StatusCode::FORBIDDEN,
            format!(
                "The presented MCP token lacks the '{}' scope this ticket requires.",
                class.group_name()
            ),
        ));
    }

    // Default 30 s, capped at 120 s, floored at 1 s.
    let ttl = req
        .ttl_seconds
        .unwrap_or(DEFAULT_TTL_SECONDS)
        .clamp(1, MAX_TTL_SECONDS);

    // Key the ticket off the same pairing key the router validates against.
    // While unpaired there is no key: once a dashboard PIN is set the ticket is
    // keyed by its salt, which is what the ground-station streams require of an
    // operator-LAN caller on an unpaired node (the edge already demanded a PIN
    // session to reach this route from there). With no PIN set, the on-box and
    // lifeline callers that reach this route open those streams by their class
    // alone, and the empty-key issuer keeps the response shape valid.
    let issuer = match state.pairing.current() {
        Pairing::Paired(key) => WsTicketIssuer::from_api_key(&key),
        Pairing::Unpaired => match state.dashboard_pin.salt() {
            Some(salt) => WsTicketIssuer::issuer_unpaired(&salt),
            None => WsTicketIssuer::from_api_key(""),
        },
        // No key anyone holds: nothing minted here could be verified.
        Pairing::Unreadable => {
            return Err(detail(StatusCode::SERVICE_UNAVAILABLE, "The pairing state on this device is unreadable. Unpair it on the device itself to recover."))
        }
    };
    let Some(ticket) = issuer.mint(&req.scope, ttl) else {
        return Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            "This device could not generate a ticket nonce. Retry shortly.",
        ));
    };

    Ok(Json(MintedTicket {
        ok: true,
        ticket: ticket.token,
        scope: ticket.scope,
        expires_at: ticket.expires_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::ws_ticket::SCOPE_MAVLINK_WS;

    #[test]
    fn ticket_scopes_cover_the_validating_handlers() {
        // Drift guard: the agent is issuer + validator, so every scope a handler
        // verifies must be mintable here. The MAVLink-WS scope the router
        // validates against must be in the set, and the four `gs.*` stream scopes
        // the ground-station relays check must all be present.
        assert!(ticket_scope_class(SCOPE_MAVLINK_WS).is_some());
        for scope in [
            "gs.pic_events",
            "gs.uplink_events",
            "gs.mesh_events",
            "gs.button_events",
            SCOPE_NAV_STREAM,
        ] {
            assert!(
                ticket_scope_class(scope).is_some(),
                "{scope} must be mintable"
            );
        }
        assert_eq!(TICKET_SCOPES.len(), 10);
        assert_eq!(ticket_scope_class(SCOPE_FC_SETUP), Some(ScopeClass::Read));
        assert_eq!(
            ticket_scope_class(SCOPE_PILOT_CONTROL),
            Some(ScopeClass::Flight)
        );
        assert_eq!(ticket_scope_class(SCOPE_NAV_STREAM), Some(ScopeClass::Read));
        assert_eq!(ticket_scope_class("gs.unknown"), None);
    }

    /// An install-progress ticket names one job; the bare scope, an empty id or
    /// an id the progress route could not serve is refused.
    #[test]
    fn install_job_tickets_are_bound_to_one_job_id() {
        assert_eq!(
            ticket_scope_class("plugins.install_job:3f2a9c1e-7b4d-4c1a-9e0f-2b6d8a1c5e7f"),
            Some(ScopeClass::Read)
        );
        for scope in [
            "plugins.install_job",
            "plugins.install_job:",
            "plugins.install_job:a|b",
            "plugins.install_job:../x",
        ] {
            assert_eq!(ticket_scope_class(scope), None, "{scope}");
        }
        assert_eq!(
            ticket_scope_class(&format!("plugins.install_job:{}", "a".repeat(129))),
            None
        );
    }

    /// A passthrough ticket names one well-formed plugin id, and a native
    /// upgrade path demands the ticket bound to its own id.
    #[test]
    fn plugin_http_tickets_are_bound_to_one_plugin() {
        // The passthrough socket can carry writes, so a read-only token cannot
        // buy one.
        assert_eq!(
            ticket_scope_class("plugins.http:com.example.web"),
            Some(ScopeClass::Admin)
        );
        assert!(!credential_allows(
            &scopes_header("read"),
            ScopeClass::Admin
        ));
        for scope in [
            "plugins.http",
            "plugins.http:",
            "plugins.http:Com.Example",
            "plugins.http:a|b",
            "plugins.http:../x",
            "plugins.http:a/b",
        ] {
            assert_eq!(ticket_scope_class(scope), None, "{scope}");
        }
        assert_eq!(
            path_bound_scope("/api/plugins/com.example.web/x/ws/live").as_deref(),
            Some("plugins.http:com.example.web")
        );
        assert_eq!(
            path_bound_scope("/api/plugins/jobs/job-1").as_deref(),
            Some("plugins.install_job:job-1")
        );
        for path in [
            "/api/plugins/com.example.web/x",
            "/api/plugins/com.example.web/config",
            "/api/plugins/jobs/a/b",
            "/api/vision/detections/ws",
        ] {
            assert_eq!(path_bound_scope(path), None, "{path}");
        }
    }

    fn scopes_header(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(MCP_SCOPES_HEADER, value.parse().unwrap());
        h
    }

    /// MCP scopes are flat: `admin` does not imply `flight`. The MAVLink
    /// WebSocket ticket is a flight-control credential, so an admin-only token
    /// must not be able to buy one.
    #[test]
    fn the_mavlink_ticket_needs_the_flight_scope() {
        assert_eq!(
            ticket_scope_class(SCOPE_MAVLINK_WS),
            Some(ScopeClass::Flight)
        );
        assert!(!credential_allows(
            &scopes_header("read,admin"),
            ScopeClass::Flight
        ));
        assert!(credential_allows(
            &scopes_header("read, flight"),
            ScopeClass::Flight
        ));
        // The read-only streams need `read`.
        assert!(credential_allows(&scopes_header("read"), ScopeClass::Read));
        assert!(!credential_allows(
            &scopes_header("flight"),
            ScopeClass::Read
        ));
    }

    /// No MCP header means the key, a dashboard session or on-box access
    /// authenticated the request; those reach every class.
    #[test]
    fn a_request_without_mcp_scopes_is_not_restricted() {
        assert!(credential_allows(&HeaderMap::new(), ScopeClass::Flight));
    }

    #[test]
    fn a_minted_ticket_verifies_under_the_same_key() {
        // What the route does (paired branch) must produce a token the router's
        // identical `from_api_key(key).verify(...)` accepts for the scope + now.
        let issuer = WsTicketIssuer::from_api_key("ados_secret");
        let t = issuer.mint(SCOPE_MAVLINK_WS, DEFAULT_TTL_SECONDS).unwrap();
        let now = ados_protocol::ws_ticket::now_unix();
        assert!(WsTicketIssuer::from_api_key("ados_secret")
            .verify(&t.token, SCOPE_MAVLINK_WS, now)
            .is_ok());
    }
}
