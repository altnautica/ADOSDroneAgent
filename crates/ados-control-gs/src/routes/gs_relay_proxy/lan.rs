//! The hotspot lane of the relay-proxy: plain HTTP to the drone's own API at
//! its address on this ground station's hotspot, WebSocket upgrades included.
//!
//! Each side proves to the other that it holds the pairing key the drone minted
//! for this station ([`ados_fleet_link`]); the key itself is never sent, and an
//! answer without the proof is a 502. What the caller authenticated to THIS node
//! with never leaves it: the request is rebuilt from a short list of headers
//! that say something about the content ([`FORWARDED_REQUEST_HEADERS`]), not
//! filtered from the caller's.
//!
//! `X-ADOS-Relayed` goes with every request, as it does over the radio, so the
//! drone itself refuses the paths and config keys that change who it trusts.
//!
//! Bodies are streamed both ways. A request may be up to [`MAX_BODY`] bytes:
//! the largest upload any drone route takes, a vision model, plus its multipart
//! framing. A longer declared length is a 413; a body that declares none and
//! runs past it is cut off there, which the caller sees as a 502.
//!
//! A drone can be set to take only signed writes (`security.hmac_enabled`). The
//! signature is made with a secret of that setting's own, not the pairing key,
//! and the drone hands it to nobody, so the station cannot sign for a caller.
//! The refusal is answered as a 403 `E_DRONE_SIGNS_WRITES` that says so. The
//! radio lane is not affected: there each request carries a ticket the drone
//! takes in place of a signature.

use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::StatusCode;
use axum::response::Response;
use http_body_util::Limited;
use tokio::net::TcpStream;

use ados_control_core::auth::RELAYED_HEADER;
use ados_control_core::proxy::{forward_over, is_websocket_upgrade, FromUpstream};
use ados_control_core::proxy_auth::is_unsigned_write_refusal;
use ados_control_core::routes::detail;
use ados_control_core::routes::ws::offered_subprotocols;
use ados_fleet_link::{Act, LinkError, LinkStream, Peer, Station, LENGTH_HEADER};
use ados_protocol::ws_ticket::{WsTicketIssuer, WS_TICKET_SUBPROTOCOL};

/// The largest request body sent to a drone.
const MAX_BODY: usize = 513 * 1024 * 1024;

/// How long a drone on the hotspot has to accept a connection. Past it the
/// request, of which nothing has been sent, goes over the radio instead.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);

/// The longest 401 body read to see why the drone refused.
const REFUSAL_LIMIT: usize = 4 * 1024;

/// The caller's headers the drone sees. None of them is a credential.
const FORWARDED_REQUEST_HEADERS: [HeaderName; 11] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::CONTENT_ENCODING,
    header::ACCEPT,
    header::ACCEPT_ENCODING,
    header::RANGE,
    header::IF_RANGE,
    header::IF_NONE_MATCH,
    header::IF_MODIFIED_SINCE,
    header::CACHE_CONTROL,
    HeaderName::from_static("last-event-id"),
];

/// The handshake headers a WebSocket upgrade needs besides.
const UPGRADE_HEADERS: [HeaderName; 5] = [
    header::CONNECTION,
    header::UPGRADE,
    header::SEC_WEBSOCKET_KEY,
    header::SEC_WEBSOCKET_VERSION,
    header::SEC_WEBSOCKET_EXTENSIONS,
];

/// How the caller of a WebSocket upgrade was admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Admitted {
    /// By this ground station's own credentials. The drone gives it the rights
    /// of its key.
    ByStation,
    /// By a ticket the drone minted. The drone goes by that ticket, so it opens
    /// the one stream the ticket names; the station only has the answer proven.
    ByDroneTicket,
}

/// A connection to `drone`; `None` when it is not there after all, or another is
/// in its place.
pub(super) async fn connect(station: &Station, drone: &Peer) -> Option<TcpStream> {
    let reach = async {
        if let Err(error) = station.greet(drone).await {
            tracing::info!(addr = %drone.addr, %error, "relay_proxy_drone_not_there");
            return None;
        }
        TcpStream::connect(drone.addr).await.ok()
    };
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, reach).await.ok()??;
    let _ = stream.set_nodelay(true);
    Some(stream)
}

/// Send `request` for `path` over `stream` to `drone`.
pub(super) async fn relay(
    station: &Station,
    stream: TcpStream,
    drone: &Peer,
    path: &str,
    admitted: Admitted,
    request: Request,
) -> Response {
    let too_long = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
        .is_some_and(|n| n > MAX_BODY as u64);
    if too_long {
        return detail(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("request body exceeds the {MAX_BODY}-byte limit"),
        );
    }
    let Some(request) = drone_request(drone, path, admitted, request) else {
        return detail(StatusCode::BAD_REQUEST, "the request cannot be relayed");
    };
    let act = match admitted {
        Admitted::ByStation => Act::Do,
        Admitted::ByDroneTicket => Act::Show,
    };
    let (request, sent) = match station.seal(drone, act, request) {
        Ok(sealed) => sealed,
        Err(error) => return detail(StatusCode::BAD_GATEWAY, error.to_string()),
    };
    let mut request = request.map(Body::new);
    if declares_much(&request) {
        let chunked = HeaderValue::from_static("chunked");
        request
            .headers_mut()
            .insert(header::TRANSFER_ENCODING, chunked);
    }
    // A WebSocket's bytes are signed on their way to and from the drone.
    let (response, line) = if is_websocket_upgrade(request.headers()) {
        let (stream, line) = LinkStream::station(stream);
        (forward_over(stream, request).await, Some(line))
    } else {
        (forward_over(stream, request).await, None)
    };
    if response.extensions().get::<FromUpstream>().is_none() {
        return response;
    }
    let mut response = match station.open(drone, &sent, line.as_ref(), response) {
        Ok(response) => response.map(Body::new),
        // Its service started anew since it was last heard.
        Err(LinkError::Refused) => {
            return detail(
                StatusCode::BAD_GATEWAY,
                "The drone has just restarted and did not take the request. Try again.",
            )
        }
        Err(error) => return detail(StatusCode::BAD_GATEWAY, error.to_string()),
    };
    // This node answers for its own origin and its own sessions.
    let headers = response.headers_mut();
    headers.remove(header::SET_COOKIE);
    let cors: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("access-control-"))
        .cloned()
        .collect();
    for name in cors {
        headers.remove(name);
    }
    explain_refusal(response).await
}

/// Whether a sealed request's body is long, or may be. Naming its encoding is
/// what keeps [`forward_over`] from putting a small request's deadline on it.
fn declares_much(request: &Request) -> bool {
    let length = request.headers().get(LENGTH_HEADER);
    let known = length.and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    length.is_some() && known.is_none_or(|n| n > 1024 * 1024)
}

/// `response`, unless it is a drone's bare refusal of an unsigned write, which
/// is answered with the reason and what to do about it.
async fn explain_refusal(response: Response) -> Response {
    let short = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
        .is_some_and(|n| n <= REFUSAL_LIMIT);
    if response.status() != StatusCode::UNAUTHORIZED || !short {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(body) = axum::body::to_bytes(body, REFUSAL_LIMIT).await else {
        return detail(
            StatusCode::BAD_GATEWAY,
            "the drone closed the connection while answering",
        );
    };
    if !is_unsigned_write_refusal(&body) {
        return Response::from_parts(parts, Body::from(body));
    }
    super::coded(
        StatusCode::FORBIDDEN,
        "E_DRONE_SIGNS_WRITES",
        "This drone takes only signed writes, and the ground station does not hold its \
         signing secret. Turn off security.hmac_enabled in the drone's own config, or send \
         the signed write to the drone itself."
            .to_string(),
    )
}

/// The caller's request as the drone receives it. The request is changed in
/// place because the upgrade a WebSocket needs rides in its extensions.
fn drone_request(
    drone: &Peer,
    path: &str,
    admitted: Admitted,
    mut request: Request,
) -> Option<Request> {
    let from = std::mem::take(request.headers_mut());
    let mut to = HeaderMap::new();
    let upgrade = is_websocket_upgrade(&from);
    let extra = if upgrade { &UPGRADE_HEADERS[..] } else { &[] };
    for name in FORWARDED_REQUEST_HEADERS.iter().chain(extra) {
        for value in from.get_all(name) {
            to.append(name, value.clone());
        }
    }
    if upgrade {
        if let Some(offer) = offer_to_drone(&from, admitted) {
            to.insert(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_str(&offer).ok()?,
            );
        }
    }
    to.insert(RELAYED_HEADER, HeaderValue::from_static("1"));
    to.insert(
        header::HOST,
        HeaderValue::from_str(&drone.addr.to_string()).ok()?,
    );
    *request.headers_mut() = to;
    *request.uri_mut() = path.parse().ok()?;
    *request.version_mut() = axum::http::Version::HTTP_11;
    Some(request.map(|body| Body::new(Limited::new(body, MAX_BODY))))
}

/// The subprotocols to offer the drone. A caller this node admitted may have
/// offered a ticket of this node's, which is a credential: only the marker
/// goes on, so the drone still selects it and a browser accepts the reply.
fn offer_to_drone(headers: &HeaderMap, admitted: Admitted) -> Option<String> {
    let mut offered = offered_subprotocols(headers);
    if admitted == Admitted::ByStation {
        if let Some(marker) = offered.iter().position(|p| p == WS_TICKET_SUBPROTOCOL) {
            if marker + 1 < offered.len() {
                offered.remove(marker + 1);
            }
        }
    }
    (!offered.is_empty()).then(|| offered.join(", "))
}

/// Whether the handshake offers a ticket minted under `api_key`, the drone's.
///
/// This proves only that the caller got it from the drone, which it reached
/// through this node with this node's credentials. The scope, the expiry and
/// the single use are the drone's to judge, the expiry by its own clock.
pub(super) fn offers_ticket_of(headers: &HeaderMap, api_key: &str) -> bool {
    let offered = offered_subprotocols(headers);
    let Some(ticket) = ados_control_core::routes::ws::extract_ticket(&offered) else {
        return false;
    };
    let mut fields = ticket.split('|').skip(1);
    let (Some(scope), Some(Ok(issued))) = (fields.next(), fields.next().map(str::parse::<i64>))
    else {
        return false;
    };
    WsTicketIssuer::from_api_key(api_key)
        .verify(ticket, scope, issued)
        .is_ok()
}
