//! The radio lane of the relay-proxy: the aux lane's Request/Response channels
//! carry an HTTP-shaped request to a drone the ground station has no IP reach
//! to.
//!
//! A 200 means the drone decoded the request, dispatched it against its own
//! HTTP API, and returned a response with the same request id. A relay ticket
//! the drone refused arrives as its 401 with
//! `{"error":"E_RELAY_TICKET","reason":...}`, relayed verbatim.
//!
//! ## Refused here, before the radio
//!
//! - A drone this ground station holds no relay secret for, or one the
//!   reconciler found holding another station's secret: 401 `E_RELAY_TICKET`
//!   with reason `no_secret` or `secret_conflict`. Neither can succeed over
//!   the radio, and answering here says why instead of spending airtime on a
//!   refusal.
//! - A body past the relay's request ceiling: 413.
//!
//! ## Bounded failure
//!
//! The proxy's per-call timeout is 10 seconds. A timeout returns a 504 Gateway
//! Timeout to the HTTP caller, so an operator sees the wedge rather than a
//! hung request. A response that arrived only in part — the radio dropped a
//! fragment — is also a 504, but says so: "the drone never answered" and "the
//! radio dropped a fragment" are different faults with different operator
//! actions. An egress failure (radio pair not open) returns a 502 Bad Gateway.

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use ados_control_core::routes::detail;
use ados_protocol::aux_rpc::{RequestParts, RpcMethod, MAX_REQUEST_BODY};
use ados_protocol::aux_rpc_proxy::{AuxRpcProxy, RpcError, RpcResponseOwned};
use ados_protocol::relay_ticket::{refusal_body, RelayTicketError, SECRET_CONFLICT_REASON};

use super::Target;
use crate::routes::gs_fleet_slot::{mint_ticket, relay_secret_state, RelaySecretState};

/// Relay `request` over the radio and project the drone's answer.
pub(super) async fn relay(
    proxy: &AuxRpcProxy,
    target: &Target<'_>,
    method: RpcMethod,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, MAX_REQUEST_BODY).await else {
        return detail(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("request body exceeds the {MAX_REQUEST_BODY}-byte relay limit"),
        );
    };
    let content_type = parts
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let call = forward(proxy, target, method, content_type.as_bytes(), &body);
    match call.await {
        Ok(resp) => relayed_response(resp),
        Err(Refusal::Ticket(reason)) => ticket_refusal(reason),
        Err(Refusal::Rpc(e)) => {
            // Without this the lane's only witness is the one HTTP caller that
            // happened to be waiting; a failing radio left no trace anywhere.
            tracing::warn!(
                error = %e,
                peer = %target.device_id,
                path = %target.path,
                "relay_proxy_call_failed"
            );
            failed_call(e)
        }
    }
}

fn failed_call(e: RpcError) -> Response {
    let (status, msg) = match e {
        RpcError::TooLarge => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "request exceeds the relay limit".to_string(),
        ),
        RpcError::Encode => (
            StatusCode::BAD_REQUEST,
            "request path, content type or target is too long to relay".to_string(),
        ),
        RpcError::Send(_) => (
            StatusCode::BAD_GATEWAY,
            "aux egress failed to send request".to_string(),
        ),
        RpcError::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            "no response from the linked drone within the bound".to_string(),
        ),
        RpcError::Incomplete { received, total } => (
            StatusCode::GATEWAY_TIMEOUT,
            format!("relay response incomplete: {received}/{total} fragments"),
        ),
        RpcError::ChannelClosed => (
            StatusCode::SERVICE_UNAVAILABLE,
            "relay-proxy channel closed mid-call".to_string(),
        ),
        RpcError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            "relay-proxy saturated; retry shortly".to_string(),
        ),
    };
    detail(status, msg)
}

/// Why a relayed call never reached the drone, or failed on the way.
#[derive(Debug)]
pub(super) enum Refusal {
    /// No ticket can be minted that the drone would accept.
    Ticket(&'static str),
    /// The radio round trip failed.
    Rpc(RpcError),
}

/// A 401 in the same shape the drone uses for its own ticket refusals, so the
/// caller handles both identically.
fn ticket_refusal(reason: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        refusal_body(reason),
    )
        .into_response()
}

/// Send one relayed request to the target, carrying a relay ticket bound to it,
/// minted from the target's registration.
///
/// The drone authorizes every relayed request before it reaches its own API,
/// and one without a ticket bound to it is answered 401 — so the ticket is
/// what makes this route reach a drone at all.
pub(super) async fn forward(
    proxy: &AuxRpcProxy,
    target: &Target<'_>,
    method: RpcMethod,
    content_type: &[u8],
    body: &[u8],
) -> Result<RpcResponseOwned, Refusal> {
    let peer = target.device_id;
    let path = target.path.as_bytes();
    if relay_secret_state(peer) == RelaySecretState::Conflict {
        return Err(Refusal::Ticket(SECRET_CONFLICT_REASON));
    }
    let ticket = mint_ticket(std::slice::from_ref(target.slot), peer, method, path, body)
        .ok_or(Refusal::Ticket(RelayTicketError::NoSecret.reason()))?;
    proxy
        .call_request(
            peer.as_bytes(),
            method,
            &RequestParts {
                path,
                content_type,
                ticket: ticket.as_bytes(),
                body,
            },
        )
        .await
        .map_err(Refusal::Rpc)
}

/// Project a completed relay call onto the HTTP response this route returns:
/// the drone's status, its body, and the headers that crossed with it.
///
/// The headers are the point. The route used to return a bare
/// `(StatusCode, Body)` tuple, which sets no headers at all, so every relayed
/// response arrived untyped — a log artifact, a CSV export, a `text/plain`
/// error and the WHEP `Location` that routes session teardown back through the
/// proxy were each delivered as a body a strict consumer refuses or a browser
/// renders as a download. The drone allow-lists what it sends
/// (`aux_rpc_handler::FORWARDED_RESPONSE_HEADERS`), so this replays that set
/// verbatim and adds nothing of its own.
pub(super) fn relayed_response(resp: RpcResponseOwned) -> Response {
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut builder = Response::builder().status(status);
    for (name, value) in &resp.headers {
        match (
            axum::http::HeaderName::from_bytes(name.as_bytes()),
            axum::http::HeaderValue::from_str(value),
        ) {
            (Ok(name), Ok(value)) => builder = builder.header(name, value),
            // A name or value the radio damaged into something the HTTP layer
            // refuses. Drop that one header and keep the body: a missing
            // content-type degrades, a failed response does not.
            _ => tracing::warn!(
                header = %name,
                "relay_proxy_dropped_malformed_response_header"
            ),
        }
    }
    builder
        .body(Body::from(resp.body))
        .unwrap_or_else(|_| (status, Body::empty()).into_response())
}
