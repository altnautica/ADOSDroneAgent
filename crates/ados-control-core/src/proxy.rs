//! Forwarding a request to another local HTTP service: a plugin's own API or
//! the media server's playback, over a Unix socket or loopback TCP.
//!
//! The forward is transparent: the same method, path, query and headers, and
//! the request body STREAMED so a large upload passes through without
//! buffering. The upstream response comes back verbatim — status, headers
//! (minus hop-by-hop), body streamed — so an SSE stream relays unbroken (no
//! `Content-Length`, the body just flows).
//!
//! A `Connection: upgrade` + `Upgrade: websocket` request is handled by a
//! transport-level upgrade passthrough: the handshake is forwarded, the `101` and
//! its headers are relayed back, and the two upgraded byte streams are spliced
//! with [`tokio::io::copy_bidirectional`].
//!
//! An absent service is the caller's answer to give (`on_absent`); one that
//! fails or stays silent mid-request is a `502` or a `504`.

use std::path::Path;

use ados_protocol::local_socket::UnixStream;
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use http::{HeaderName, StatusCode};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;

use crate::routes::detail;

/// Hop-by-hop response headers stripped before relaying the upstream response:
/// they describe THIS connection, not the proxied payload, so forwarding them
/// would mislead the downstream client. `Upgrade` is stripped on the normal path
/// (the upgrade path handles it explicitly). All compared case-insensitively
/// (`HeaderName` is already lowercase).
const HOP_BY_HOP: [&str; 6] = [
    "connection",
    "keep-alive",
    "transfer-encoding",
    "upgrade",
    "proxy-authenticate",
    "proxy-authorization",
];

/// How long the upstream has to send a response HEAD. The head of an SSE
/// stream arrives at once and its body then flows unbounded, so this bounds a
/// wedged handler without cutting a live stream.
const UPSTREAM_HEAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The largest request body the head deadline applies to. A handler answers
/// only after reading the body, so a large streamed upload over a slow link
/// could not meet a fixed deadline; those run unbounded.
const HEAD_DEADLINE_MAX_BODY: u64 = 1024 * 1024;

/// Forward a plain (non-upgrade) request to a local HTTP-over-Unix-socket
/// service: a fresh HTTP/1.1 connection, the body streamed both ways. A request
/// with at most a small body must get its response head within
/// [`UPSTREAM_HEAD_TIMEOUT`], else `504`: a wedged handler must not hold the
/// front's connection and file descriptor forever. Answers `on_absent()` when
/// nothing serves the socket, and 502 when the service accepted the request
/// but failed before answering.
pub async fn forward_plain(
    socket: &Path,
    request: Request,
    on_absent: impl FnOnce() -> Response,
) -> Response {
    forward_within(socket, request, UPSTREAM_HEAD_TIMEOUT, on_absent).await
}

/// Forward any request, WebSocket upgrades included, to a local
/// HTTP-over-Unix-socket service, answering `on_absent()` when nothing serves
/// the socket (or a WebSocket handshake breaks), and 502 when a plain request
/// was accepted but failed before answering.
pub async fn forward(
    socket: &Path,
    request: Request,
    on_absent: impl FnOnce() -> Response,
) -> Response {
    if is_websocket_upgrade(request.headers()) {
        return proxy_upgrade_within(socket, request, UPSTREAM_HEAD_TIMEOUT, on_absent).await;
    }
    forward_plain(socket, request, on_absent).await
}

/// Forward any request, WebSocket upgrades included, over a connection the
/// caller already opened, with the same streaming and the same deadlines. The
/// caller aims the request and sets its headers. Answers 502 when the far end
/// fails before answering and 504 when it stays silent.
pub async fn forward_over<S>(stream: S, request: Request) -> Response
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let broken = || {
        detail(
            StatusCode::BAD_GATEWAY,
            "the upstream API closed the connection",
        )
    };
    if is_websocket_upgrade(request.headers()) {
        upgrade_over(stream, request, UPSTREAM_HEAD_TIMEOUT, broken).await
    } else {
        exchange_over(stream, request, UPSTREAM_HEAD_TIMEOUT, broken).await
    }
}

async fn forward_within(
    socket: &Path,
    request: Request,
    head_timeout: std::time::Duration,
    on_absent: impl FnOnce() -> Response,
) -> Response {
    match UnixStream::connect(socket).await {
        Ok(stream) => exchange_over(stream, request, head_timeout, on_absent).await,
        Err(_) => on_absent(),
    }
}

async fn exchange_over<S>(
    stream: S,
    request: Request,
    head_timeout: std::time::Duration,
    on_absent: impl FnOnce() -> Response,
) -> Response
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    // Drive the upstream connection on its own task. `handshake` returns a sender
    // and a connection future that must be polled for the exchange to progress.
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await
    {
        Ok(pair) => pair,
        Err(_) => return on_absent(),
    };
    let conn_task = tokio::spawn(async move {
        // The connection ends when the response body is fully read or the peer
        // closes; an error here is just the connection ending, not a route fault.
        let _ = conn.await;
    });

    let bounded = has_small_body(request.headers());
    // The axum request body implements `http_body::Body`, so it forwards as the
    // upstream request body directly — no buffering, a large upload streams.
    let exchange = sender.send_request(request);
    let result = if bounded {
        match tokio::time::timeout(head_timeout, exchange).await {
            Ok(r) => r,
            Err(_) => {
                // Drop the upstream connection with the abandoned exchange.
                conn_task.abort();
                return detail(
                    StatusCode::GATEWAY_TIMEOUT,
                    "the upstream service did not answer in time",
                );
            }
        }
    } else {
        exchange.await
    };
    match result {
        Ok(upstream) => relay_response(upstream),
        // The upstream accepted the connection but the exchange failed (it
        // closed mid-request, or sent a malformed reply). That is not an absent
        // route: the request may already have had its side effect, so say the
        // upstream failed rather than that nothing is there.
        Err(e) => {
            tracing::warn!(error = %e, "upstream_failed_mid_request");
            detail(
                StatusCode::BAD_GATEWAY,
                "the upstream API failed mid-request",
            )
        }
    }
}

/// Whether a request's body is known to be no larger than
/// [`HEAD_DEADLINE_MAX_BODY`]: no body at all, or a `Content-Length` within it.
fn has_small_body(headers: &http::HeaderMap) -> bool {
    if headers.contains_key(http::header::TRANSFER_ENCODING) {
        return false;
    }
    match headers.get(http::header::CONTENT_LENGTH) {
        None => true,
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .is_some_and(|n| n <= HEAD_DEADLINE_MAX_BODY),
    }
}

/// Turn the upstream `Response<Incoming>` into an axum response: copy the status,
/// copy every header except the hop-by-hop set, and stream the body through
/// unbuffered.
///
/// `pub(crate)` because the ground-station recordings routes relay mediamtx's
/// loopback playback server through the same one-shot HTTP/1.1 exchange, and a
/// clip is a whole video file: it MUST stream rather than be buffered, which is
/// exactly what this does.
pub fn relay_response(upstream: http::Response<Incoming>) -> Response {
    let (parts, body) = upstream.into_parts();
    let mut out = Response::new(Body::new(body));
    *out.status_mut() = parts.status;
    let headers = out.headers_mut();
    for (name, value) in parts.headers.iter() {
        if is_hop_by_hop(name) {
            continue;
        }
        headers.append(name.clone(), value.clone());
    }
    out.extensions_mut().insert(FromUpstream);
    out
}

/// On a response the far end sent, and not on one this module answered in its
/// place.
#[derive(Clone, Copy, Debug)]
pub struct FromUpstream;

/// True when the request is a WebSocket upgrade handshake (`Connection` lists
/// `upgrade` AND `Upgrade: websocket`), so it routes through the transport-level
/// upgrade passthrough rather than the plain request/response path.
pub fn is_websocket_upgrade(headers: &http::HeaderMap) -> bool {
    let connection_has_upgrade = headers
        .get(http::header::CONNECTION)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.to_ascii_lowercase()
                .split(',')
                .any(|t| t.trim() == "upgrade")
        })
        .unwrap_or(false);
    let upgrade_is_websocket = headers
        .get(http::header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false);
    connection_has_upgrade && upgrade_is_websocket
}

/// Forward a WebSocket upgrade: send the handshake to the upstream, relay the
/// `101` + its headers back, and splice the two upgraded byte streams with
/// `copy_bidirectional`. Both legs register an `on_upgrade` callback; once the
/// `101` is in flight in both directions the upgraded streams carry the WebSocket
/// frames verbatim. The front does not parse the frames — it is a byte pipe.
async fn proxy_upgrade_within(
    socket: &Path,
    request: Request,
    head_timeout: std::time::Duration,
    on_absent: impl FnOnce() -> Response,
) -> Response {
    let stream = match UnixStream::connect(socket).await {
        Ok(s) => s,
        Err(_) => return on_absent(),
    };
    upgrade_over(stream, request, head_timeout, on_absent).await
}

/// Forward a WebSocket upgrade to a loopback TCP service (the MAVLink
/// WebSocket), splicing the two upgraded streams the same way as the Unix
/// passthrough. `on_absent()` answers when nothing accepts the connection or
/// the handshake breaks; a non-101 upstream reply is relayed as-is.
pub async fn forward_websocket_tcp(
    addr: std::net::SocketAddr,
    request: Request,
    on_absent: impl FnOnce() -> Response,
) -> Response {
    let stream = match tokio::net::TcpStream::connect(addr).await {
        Ok(s) => s,
        Err(_) => return on_absent(),
    };
    let _ = stream.set_nodelay(true);
    upgrade_over(stream, request, UPSTREAM_HEAD_TIMEOUT, on_absent).await
}

async fn upgrade_over<S>(
    stream: S,
    mut request: Request,
    head_timeout: std::time::Duration,
    on_absent: impl FnOnce() -> Response,
) -> Response
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await
    {
        Ok(pair) => pair,
        Err(_) => return on_absent(),
    };
    // The upgrade-bearing connection must keep being driven AFTER the response so
    // hyper can surface the upgraded IO; `with_upgrades` exposes it.
    let conn_task = tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });

    // Register the downstream (client) on-upgrade future BEFORE forwarding the
    // head. `on(&mut request)` takes the `OnUpgrade` extension the server
    // connection stamped on the request, leaving the request itself intact to
    // forward to the upstream verbatim.
    let downstream_on_upgrade = hyper::upgrade::on(&mut request);

    // The handshake answer is bounded like a plain request's head: a
    // handler that never answers the upgrade must not hold this connection, the
    // upstream socket and the driver task forever.
    let upstream = match tokio::time::timeout(head_timeout, sender.send_request(request)).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(_)) => return on_absent(),
        Err(_) => {
            conn_task.abort();
            return detail(
                StatusCode::GATEWAY_TIMEOUT,
                "the upstream service did not answer the upgrade in time",
            );
        }
    };

    // A non-101 upstream reply (it declined the upgrade) is relayed as-is.
    if upstream.status() != StatusCode::SWITCHING_PROTOCOLS {
        return relay_response(upstream);
    }

    // Build the 101 response to send back downstream, copying the upstream's
    // switch headers (Sec-WebSocket-Accept, etc.) minus hop-by-hop.
    let mut switching = Response::new(Body::empty());
    *switching.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    switching.extensions_mut().insert(FromUpstream);
    {
        let headers = switching.headers_mut();
        for (name, value) in upstream.headers().iter() {
            if is_hop_by_hop(name) && name.as_str() != "upgrade" && name.as_str() != "connection" {
                continue;
            }
            headers.append(name.clone(), value.clone());
        }
    }

    // Take the upstream's on-upgrade future, then splice the two upgraded streams
    // once both sides have switched.
    let upstream_on_upgrade = hyper::upgrade::on(upstream);
    tokio::spawn(async move {
        match tokio::try_join!(downstream_on_upgrade, upstream_on_upgrade) {
            Ok((downstream_upgraded, upstream_upgraded)) => {
                let mut a = TokioIo::new(downstream_upgraded);
                let mut b = TokioIo::new(upstream_upgraded);
                // Pipe bytes both directions until either side closes.
                let _ = tokio::io::copy_bidirectional(&mut a, &mut b).await;
            }
            Err(e) => {
                tracing::debug!(error = %e, "websocket upgrade did not complete on both legs");
            }
        }
    });

    switching
}

/// Whether a response header is hop-by-hop (describes the connection, not the
/// payload) and so must not be relayed. Compared case-insensitively against the
/// already-lowercase [`HOP_BY_HOP`] set.
fn is_hop_by_hop(name: &HeaderName) -> bool {
    HOP_BY_HOP.iter().any(|h| name.as_str() == *h)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use http_body_util::BodyExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::UnixListener;

    /// Serve one canned HTTP/1.1 response on a Unix socket, then exit. Drains the
    /// request head so the client's write completes before replying. Same shape as the
    /// logd client's `serve_once` test helper.
    fn serve_once(listener: UnixListener, response: Vec<u8>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            if let Ok((mut conn, _addr)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = conn.read(&mut buf).await;
                let _ = conn.write_all(&response).await;
                let _ = conn.flush().await;
            }
        })
    }

    fn http_ok(json_body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json_body.len(),
            json_body
        )
        .into_bytes()
    }

    /// Read an axum response body to bytes for an assertion.
    async fn body_bytes(resp: Response) -> Vec<u8> {
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec()
    }

    /// What a caller answers when nothing serves the socket.
    fn absent() -> Response {
        detail(StatusCode::NOT_FOUND, "Not Found")
    }

    #[tokio::test]
    async fn forwards_and_relays_byte_faithfully() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upstream.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let canned = r#"{"ok": true, "value": 42}"#;
        let server = serve_once(listener, http_ok(canned));

        let request = http::Request::builder()
            .method(http::Method::GET)
            .uri("/api/flights")
            .body(Body::empty())
            .unwrap();
        let resp = forward(&path, request, absent).await;

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        let body = body_bytes(resp).await;
        assert_eq!(body, canned.as_bytes());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn relays_a_non_200_status_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upstream.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let resp_bytes =
            b"HTTP/1.1 418 I'm a teapot\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbrew"
                .to_vec();
        let server = serve_once(listener, resp_bytes);

        let request = http::Request::builder()
            .uri("/api/anything")
            .body(Body::empty())
            .unwrap();
        let resp = forward(&path, request, absent).await;
        assert_eq!(resp.status(), StatusCode::IM_A_TEAPOT);
        let body = body_bytes(resp).await;
        assert_eq!(body, b"brew");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_absent_socket_is_the_callers_answer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.sock");
        let request = http::Request::builder()
            .uri("/api/flights")
            .body(Body::empty())
            .unwrap();
        let resp = forward(&path, request, absent).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_bytes(resp).await;
        assert_eq!(body, br#"{"detail":"Not Found"}"#);
    }

    #[tokio::test]
    async fn an_upstream_that_drops_mid_request_is_a_502_not_a_404() {
        // The service accepts the connection, reads the request, then closes
        // without answering: the request may have had a side effect, so it must
        // not read as "route does not exist".
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upstream.sock");
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
            }
        });
        let request = http::Request::builder()
            .method("POST")
            .uri("/api/unknown/thing")
            .body(Body::from("{}"))
            .unwrap();
        let resp = forward(&path, request, absent).await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn a_wedged_upstream_is_a_504_not_a_hang() {
        // The service accepts and reads the request, then never answers.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upstream.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let _wedged = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = conn.read(&mut buf).await;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        });
        let request = http::Request::builder()
            .uri("/api/flights")
            .body(Body::empty())
            .unwrap();
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            forward_within(
                &path,
                request,
                std::time::Duration::from_millis(200),
                absent,
            ),
        )
        .await
        .expect("the proxy must not wait on a wedged upstream");
        assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    }

    #[tokio::test]
    async fn a_wedged_upgrade_handshake_is_a_504_not_a_hang() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upstream.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let _wedged = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = conn.read(&mut buf).await;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        });
        let request = http::Request::builder()
            .uri("/api/plugins/jobs/abc")
            .header(http::header::CONNECTION, "upgrade")
            .header(http::header::UPGRADE, "websocket")
            .body(Body::empty())
            .unwrap();
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            proxy_upgrade_within(
                &path,
                request,
                std::time::Duration::from_millis(200),
                absent,
            ),
        )
        .await
        .expect("the proxy must not wait on a wedged upgrade");
        assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    }

    #[test]
    fn only_small_or_absent_bodies_get_the_head_deadline() {
        let mut h = http::HeaderMap::new();
        assert!(has_small_body(&h));
        h.insert(
            http::header::CONTENT_LENGTH,
            HeaderValue::from_static("512"),
        );
        assert!(has_small_body(&h));
        h.insert(
            http::header::CONTENT_LENGTH,
            HeaderValue::from_static("52428800"),
        );
        assert!(
            !has_small_body(&h),
            "a large upload may take longer than the deadline"
        );
        let mut chunked = http::HeaderMap::new();
        chunked.insert(
            http::header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );
        assert!(!has_small_body(&chunked));
    }

    #[test]
    fn websocket_upgrade_is_detected() {
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::CONNECTION,
            HeaderValue::from_static("Upgrade"),
        );
        headers.insert(http::header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(is_websocket_upgrade(&headers));

        // A plain request is not an upgrade.
        let plain = http::HeaderMap::new();
        assert!(!is_websocket_upgrade(&plain));

        // Connection: keep-alive (no upgrade token) is not an upgrade even with an
        // Upgrade header present.
        let mut mixed = http::HeaderMap::new();
        mixed.insert(
            http::header::CONNECTION,
            HeaderValue::from_static("keep-alive"),
        );
        mixed.insert(http::header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(!is_websocket_upgrade(&mixed));
    }

    #[test]
    fn hop_by_hop_headers_are_recognised() {
        assert!(is_hop_by_hop(&HeaderName::from_static("connection")));
        assert!(is_hop_by_hop(&HeaderName::from_static("transfer-encoding")));
        assert!(is_hop_by_hop(&HeaderName::from_static("upgrade")));
        assert!(!is_hop_by_hop(&HeaderName::from_static("content-type")));
        assert!(!is_hop_by_hop(&HeaderName::from_static("x-ados-key")));
    }
}
