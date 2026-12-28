//! Ground-station relay-proxy route: forward an HTTP request to a drone of this
//! station's fleet, over whichever link reaches it.
//!
//! **`{GET,POST,PUT,DELETE,PATCH} /api/v1/ground-station/relay-proxy/{peer_device_id}/*path`**
//!
//! A drone that answered over this station's hotspot in the last few seconds
//! ([`ados_control_core::lan_links`]) is sent the request there ([`lan`]); any
//! other gets it over the radio's aux lane ([`radio`]), and so does one that
//! turns out not to accept the connection, because nothing was sent yet. The
//! caller sees no difference: the same URL, and the drone's own HTTP status and
//! body rather than a wrapped envelope. Ground-station profile only: the same
//! gate as `gs_relayed_status.rs`.
//!
//! ## Refused here, on either link
//!
//! - A peer that is not in the fleet registry: 404 `E_PEER_NOT_LINKED`.
//! - A path that changes who the drone trusts (unpair, factory reset, its
//!   credentials): 403. The drone refuses these as well.
//! - A path that is not in canonical form, or holds control characters: 400.
//!
//! ## WebSockets
//!
//! An upgrade is carried over the hotspot only; for a drone that is not on it
//! the answer is 409 `E_WS_NEEDS_LAN`. A client that can set headers
//! authenticates to this node as usual. A browser mints the drone's ticket
//! through this same route (`POST .../api/_ws/ticket`) and offers it on the
//! handshake.
//!
//! The streams that fly the aircraft are not carried ([`FLIGHT_STREAMS`]): this
//! station serves its own, which hold a command back when it must be and give
//! the sticks to one source. A second way in would pass both by.

mod lan;
mod radio;

use std::net::SocketAddr;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;

use ados_control_core::auth;
use ados_control_core::lan_links::LanLinks;
use ados_control_core::mcp::MCP_SCOPES_HEADER;
use ados_control_core::proxy::is_websocket_upgrade;
use ados_control_core::routes::detail;
use ados_control_core::routes::ws::{ws_reject, DroneTicketUnverified};
use ados_control_core::routes::ws_ticket::SCOPE_PILOT_CONTROL;
use ados_control_core::state::AppState;
use ados_fleet_link::{Peer, Station};
use ados_groundlink::FleetSlot;
use ados_protocol::aux_rpc::RpcMethod;
use ados_protocol::aux_rpc_proxy::AuxRpcProxy;

use lan::Admitted;

/// The port of a drone's HTTP API.
const DRONE_HTTP_PORT: u16 = 8080;

/// The drone's ticket mint.
const TICKET_PATH: &str = "/api/_ws/ticket";

/// The largest ticket request read to check its scope.
const TICKET_BODY_LIMIT: usize = 4 * 1024;

/// The drone's streams that carry sticks and commands.
const FLIGHT_STREAMS: [&str; 2] = ["/api/v1/pilot/stream", "/api/mavlink/ws"];

/// What reaches the fleet's drones.
struct Links<'a> {
    /// The aux lane's caller; `None` when it was not started on this node.
    radio: Option<&'a AuxRpcProxy>,
    lan: &'a LanLinks,
    /// The client the hotspot drones are asked with.
    station: &'a Station,
    drone_port: u16,
}

/// The drone a request is for, and the still-encoded path and query it wants.
struct Target<'a> {
    device_id: &'a str,
    slot: &'a FleetSlot,
    path: &'a str,
}

/// Handle a relay-proxy request. The path captures `peer_device_id` (the
/// linked drone's device id) and `path` (the rest of the URL, starting with
/// a `/`). The HTTP method, content type and body are taken from the incoming
/// request.
pub async fn handle(
    State(state): State<AppState>,
    Path((peer_device_id, _decoded_path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let control = crate::routes::gs_fleet_members::fleet_control();
    let links = Links {
        radio: state.aux_rpc_proxy.as_deref(),
        lan: &state.lan_links,
        station: control.http.station(),
        drone_port: DRONE_HTTP_PORT,
    };
    let slots = crate::routes::gs_fleet_slot::registered_slots();
    dispatch(&links, &slots, &peer_device_id, request).await
}

async fn dispatch(
    links: &Links<'_>,
    slots: &[FleetSlot],
    device_id: &str,
    mut request: Request,
) -> Response {
    let slot = slots.iter().find(|s| s.device_id == device_id);
    let lan = slot.and_then(|s| s.lan.as_ref());

    // Settled before anything is said about the request: until its ticket has
    // been checked, this caller has shown no credential.
    let by_ticket = request
        .extensions()
        .get::<DroneTicketUnverified>()
        .is_some();
    if by_ticket && !lan.is_some_and(|l| lan::offers_ticket_of(request.headers(), &l.api_key)) {
        return ws_reject();
    }

    let Some(method) = RpcMethod::from_http_method(request.method().as_str()) else {
        return detail(
            StatusCode::METHOD_NOT_ALLOWED,
            format!("method {} not supported by relay-proxy", request.method()),
        );
    };
    let (path, decided) = match forward_path(request.uri()) {
        Ok(paths) => paths,
        Err(refusal) => return *refusal,
    };
    if auth::relay_forbidden(&decided) {
        tracing::warn!(path = %decided, "relay_proxy_forbidden_path_refused");
        return detail(
            StatusCode::FORBIDDEN,
            "This path cannot be reached through the ground station. Use the drone's own address.",
        );
    }
    let Some(slot) = slot else {
        return coded(
            StatusCode::NOT_FOUND,
            "E_PEER_NOT_LINKED",
            format!("{device_id} is not a drone linked to this ground station"),
        );
    };
    let target = Target {
        device_id,
        slot,
        path: &path,
    };

    if request.method() == Method::POST && decided == TICKET_PATH {
        request = match checked_mint(request).await {
            Ok(request) => request,
            Err(refusal) => return *refusal,
        };
    }
    if is_websocket_upgrade(request.headers()) {
        let admitted = if by_ticket {
            Admitted::ByDroneTicket
        } else {
            Admitted::ByStation
        };
        return upgrade(links, &target, &decided, admitted, request).await;
    }

    if let Some(drone) = live(links, &target) {
        if let Some(stream) = lan::connect(links.station, &drone).await {
            let by = Admitted::ByStation;
            return lan::relay(links.station, stream, &drone, target.path, by, request).await;
        }
        tracing::info!(peer = %device_id, "relay_proxy_hotspot_unreachable_using_radio");
    }
    match links.radio {
        Some(proxy) => radio::relay(proxy, &target, method, request).await,
        None => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            "relay-proxy not initialised on this node",
        ),
    }
}

/// The target's API on the hotspot, when it is there now.
fn live(links: &Links<'_>, target: &Target<'_>) -> Option<Peer> {
    let link = target.slot.lan.as_ref()?;
    links.lan.is_live(target.device_id).then(|| {
        let addr = SocketAddr::from((link.addr, links.drone_port));
        Peer::new(addr, &link.api_key)
    })
}

async fn upgrade(
    links: &Links<'_>,
    target: &Target<'_>,
    decided: &str,
    admitted: Admitted,
    request: Request,
) -> Response {
    if FLIGHT_STREAMS.contains(&decided) {
        return coded(
            StatusCode::FORBIDDEN,
            "E_FLIGHT_STREAM",
            "Fly this drone through the ground station's own stream".to_string(),
        );
    }
    // An automation token reads and writes over REST. The drone would see the
    // ground station's key, not the token, and could not hold it to its scopes.
    if request.headers().contains_key(MCP_SCOPES_HEADER) {
        return detail(
            StatusCode::FORBIDDEN,
            "MCP tokens cannot open a stream on a linked drone.",
        );
    }
    let on_hotspot = match live(links, target) {
        Some(drone) => lan::connect(links.station, &drone)
            .await
            .map(|s| (s, drone)),
        None => None,
    };
    let Some((stream, drone)) = on_hotspot else {
        return coded(
            StatusCode::CONFLICT,
            "E_WS_NEEDS_LAN",
            format!(
                "{} is not on this ground station's hotspot, and the radio carries no WebSocket",
                target.device_id
            ),
        );
    };
    lan::relay(
        links.station,
        stream,
        &drone,
        target.path,
        admitted,
        request,
    )
    .await
}

/// Refuse the ticket requests this route must not pass on, and hand the rest
/// back unread. A ticket for the pilot stream would open the stream on the
/// drone itself. An MCP token's scopes stop at this node, so the drone would
/// mint it a ticket for anything.
async fn checked_mint(request: Request) -> Result<Request, Box<Response>> {
    if request.headers().contains_key(MCP_SCOPES_HEADER) {
        return Err(Box::new(detail(
            StatusCode::FORBIDDEN,
            "MCP tokens cannot mint a ticket on a linked drone.",
        )));
    }
    let (parts, body) = request.into_parts();
    let body: Bytes = axum::body::to_bytes(body, TICKET_BODY_LIMIT)
        .await
        .map_err(|_| {
            Box::new(detail(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Ticket request too large.",
            ))
        })?;
    let scope = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("scope")?.as_str().map(str::to_owned));
    if scope.as_deref() == Some(SCOPE_PILOT_CONTROL) {
        return Err(Box::new(coded(
            StatusCode::FORBIDDEN,
            "E_FLIGHT_STREAM",
            "Fly this drone through the ground station's own stream".to_string(),
        )));
    }
    Ok(Request::from_parts(parts, Body::from(body)))
}

/// `{"detail": {"error": {"code", "message"}}}`.
fn coded(status: StatusCode, code: &str, message: String) -> Response {
    use axum::response::IntoResponse;
    let body = serde_json::json!({"detail": {"error": {"code": code, "message": message}}});
    (status, axum::Json(body)).into_response()
}

/// The path and query to send to the drone, still encoded, and the decoded path
/// every refusal is decided on.
///
/// Built from the RAW request path: the wildcard capture is percent-decoded,
/// and a decoded space, `?`, `#` or `/` would change or break the request line
/// the drone sees. The query string travels too — `/api/logs?limit=5` reaching
/// the drone as `/api/logs` would silently serve endpoint defaults instead of
/// what the caller asked for.
fn forward_path(uri: &axum::http::Uri) -> Result<(String, String), Box<Response>> {
    let bad = |why: &str| Box::new(detail(StatusCode::BAD_REQUEST, why));
    let path = raw_forward_path(uri.path()).ok_or_else(|| bad("relay path is missing"))?;
    let decided = auth::decision_path(path).map_err(|_| bad(auth::PathRejection::MESSAGE))?;
    let full = match uri.query().filter(|q| !q.is_empty()) {
        Some(q) => format!("{path}?{q}"),
        None => path.to_string(),
    };
    if !path_is_safe(&full) {
        return Err(bad("relay path contains control characters or spaces"));
    }
    Ok((full, decided))
}

/// The still-encoded path to forward: everything after the peer segment of the
/// raw request path, starting with its `/`. `None` when there is nothing after
/// the peer.
fn raw_forward_path(uri_path: &str) -> Option<&str> {
    let rest = uri_path.strip_prefix("/api/v1/ground-station/relay-proxy/")?;
    let slash = rest.find('/')?;
    Some(&rest[slash..]).filter(|p| p.len() > 1)
}

/// Whether a relay path may be forwarded.
///
/// The path is forwarded still percent-encoded, so a raw control character or
/// space here came from a client that sent one unencoded. Over the radio the
/// drone interpolates this path straight into the request line of the HTTP/1.1
/// request it makes against its OWN API — a call that arrives over genuine
/// loopback and is therefore fully on-box trusted — so an unfiltered control
/// character is header injection into a trusted context, and a space splits
/// the request line. The drone rejects both independently; neither end may
/// trust the other's validation.
fn path_is_safe(path: &str) -> bool {
    !path.bytes().any(|b| b <= 0x20 || b == 0x7F)
}

#[cfg(test)]
mod lan_tests;
#[cfg(test)]
mod tests;
