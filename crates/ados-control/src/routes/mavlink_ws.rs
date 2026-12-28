//! `GET /api/mavlink/ws`: the MAVLink WebSocket on the control front's own
//! origin.
//!
//! A page that reaches the node over the tailnet HTTPS address can only open
//! a WebSocket on that same origin, so this route upgrades and splices the
//! connection into the MAVLink router's WebSocket on loopback. The router
//! decides admission itself: the connection is forwarded with
//! `X-Forwarded-For: <caller>`, which makes every caller here remote to the
//! router, so it demands the same one-shot ticket (offered in
//! `Sec-WebSocket-Protocol`, passed through untouched) as a remote connection
//! to its own port. `?device=<id>`, which names one drone of a ground station's fleet,
//! is the router's to read and refuse; nothing else on the query reaches it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::response::Response;

use ados_control_core::proxy::{forward_websocket_tcp, is_websocket_upgrade};
use ados_control_core::routes::detail;
use ados_control_core::serve::PeerAddr;
use ados_protocol::pairing_posture::FORWARDED_HEADERS;
use ados_protocol::ws_ticket::MAVLINK_WS_DEVICE_PARAM;

/// The MAVLink router's WebSocket.
pub const MAVLINK_WS_UPSTREAM: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8765);

/// `GET /api/mavlink/ws` → the MAVLink WebSocket, or `400` without an upgrade
/// and `503` when the router's WebSocket is not running.
pub async fn proxy_mavlink_ws(request: Request) -> Response {
    if !is_websocket_upgrade(request.headers()) {
        return detail(StatusCode::BAD_REQUEST, "WebSocket upgrade required.");
    }
    forward_websocket_tcp(MAVLINK_WS_UPSTREAM, upstream_request(request), || {
        detail(
            StatusCode::SERVICE_UNAVAILABLE,
            "The MAVLink WebSocket is not running.",
        )
    })
    .await
}

/// The router's root, with the caller's device parameter as it was given.
fn router_uri(query: Option<&str>) -> Uri {
    let kept: Vec<&str> = query
        .unwrap_or_default()
        .split('&')
        .filter(|pair| pair.split('=').next() == Some(MAVLINK_WS_DEVICE_PARAM))
        .collect();
    if kept.is_empty() {
        return Uri::from_static("/");
    }
    // Pieces of a query that already parsed.
    format!("/?{}", kept.join("&"))
        .parse()
        .unwrap_or_else(|_| Uri::from_static("/?device="))
}

/// The handshake as the router sees it: aimed at its root, with every
/// client-supplied forwarding header replaced by one naming the caller (the
/// on-box operator socket carries no peer and is named as loopback).
fn upstream_request(mut request: Request) -> Request {
    let caller = request
        .extensions()
        .get::<PeerAddr>()
        .map(|p| p.0.ip().to_canonical())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let headers = request.headers_mut();
    for name in FORWARDED_HEADERS {
        headers.remove(name);
    }
    if let Ok(value) = HeaderValue::from_str(&caller.to_string()) {
        headers.insert("x-forwarded-for", value);
    }
    *request.uri_mut() = router_uri(request.uri().query());
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[test]
    fn the_router_sees_the_caller_as_forwarded_and_keeps_the_ticket() {
        let mut request = axum::http::Request::builder()
            .uri("/api/mavlink/ws?x=1&device=drone-0007")
            .header("x-forwarded-for", "203.0.113.7")
            .header("cf-connecting-ip", "203.0.113.8")
            .header("sec-websocket-protocol", "ados-ticket.abc")
            .body(Body::empty())
            .unwrap();
        request
            .extensions_mut()
            .insert(PeerAddr("100.127.255.254:50123".parse().unwrap()));
        let out = upstream_request(request);
        assert_eq!(
            out.uri(),
            "/?device=drone-0007",
            "the one parameter the router reads"
        );
        assert_eq!(out.headers()["x-forwarded-for"], "100.127.255.254");
        assert!(out.headers().get("cf-connecting-ip").is_none());
        assert_eq!(out.headers()["sec-websocket-protocol"], "ados-ticket.abc");
    }

    #[test]
    fn an_operator_socket_caller_is_named_as_loopback() {
        let request = axum::http::Request::builder()
            .uri("/api/mavlink/ws")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            upstream_request(request).headers()["x-forwarded-for"],
            "127.0.0.1"
        );
    }

    #[tokio::test]
    async fn a_plain_get_is_refused() {
        let request = axum::http::Request::builder()
            .uri("/api/mavlink/ws")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            proxy_mavlink_ws(request).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
}
