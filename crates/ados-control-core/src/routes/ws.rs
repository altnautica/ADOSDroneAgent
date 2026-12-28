//! The WebSocket seams every native stream shares: the handshake auth decision,
//! the bounded send, and the keepalive beat.
//!
//! Streams are upgraded past the HTTP auth edge, so each handler enforces the
//! agent's WebSocket auth contract itself through [`decide_ws_auth`]:
//!
//! * **Unpaired** ⇒ open to the on-box operator and the first-boot lifelines;
//!   an operator-LAN caller presents a ticket minted under the dashboard-PIN
//!   salt (the same PIN bar every unpaired data route sets).
//! * **Paired + a valid `X-ADOS-Key` handshake header** ⇒ open (native clients
//!   that control handshake headers).
//! * **Paired + a valid `Sec-WebSocket-Protocol: ados-ws-ticket, <token>`** ⇒
//!   open (a browser cannot set a custom handshake header, so the GCS mints a
//!   one-shot HMAC ticket via `POST /api/_ws/ticket` and presents it through the
//!   subprotocol list; the agent echoes the marker back per RFC 6455). The
//!   ticket is bound to a per-route scope so a ticket for one stream cannot be
//!   replayed against another.
//! * **Otherwise** ⇒ rejected with a `401` before any frame flows.
//!
//! Every stream sends a `{"kind":"keepalive"}` text frame plus a WebSocket Ping
//! every 5 s, bounds each send by a timeout, and closes a client it has not
//! heard from (no Pong, no frame) for 30 s, so a client that vanished without a
//! FIN releases its task and its upstream subscription.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::Extension;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::Value;
use tokio::time::{Instant, MissedTickBehavior};

use ados_protocol::pairing_posture::{CallerClass, Pairing};
use ados_protocol::ws_ticket::{now_unix, WsTicketIssuer, WS_TICKET_SUBPROTOCOL};

use crate::state::AppState;

/// How often every stream sends [`KEEPALIVE_FRAME`] and a Ping. Each stream
/// emits only on change, so without this a quiet healthy stream and a peer that
/// vanished without a FIN look identical to the client, which drops and redials
/// a socket that stays silent for 15 s.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// The liveness frame. It carries no event; the GCS discards it after feeding
/// its liveness timer.
pub const KEEPALIVE_FRAME: &str = r#"{"kind":"keepalive"}"#;

/// Upper bound on one outbound frame. A client that stops reading fills the TCP
/// window; past this the stream gives up on it instead of blocking forever.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// A client silent this long (no Pong to six Pings, no frame) is treated as gone.
pub const PEER_SILENCE_LIMIT: Duration = Duration::from_secs(30);

/// A ticker whose first tick lands one [`KEEPALIVE_INTERVAL`] after accept; a
/// late tick is delayed rather than burst.
pub fn keepalive_ticker() -> tokio::time::Interval {
    let mut ticker =
        tokio::time::interval_at(Instant::now() + KEEPALIVE_INTERVAL, KEEPALIVE_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker
}

/// Send one frame, giving up after [`SEND_TIMEOUT`]. False when the client is
/// gone or not draining its socket.
pub async fn send_bounded(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(msg)).await,
        Ok(Ok(()))
    )
}

/// Serialize `value` and send it as one bounded text frame.
pub async fn send_json(socket: &mut WebSocket, value: &Value) -> bool {
    match serde_json::to_string(value) {
        Ok(text) => send_bounded(socket, Message::Text(text.into())).await,
        // A value that cannot serialize is skipped, not a dead client.
        Err(_) => true,
    }
}

/// One keepalive beat: give up on a client silent past [`PEER_SILENCE_LIMIT`],
/// otherwise send the keepalive text frame and a Ping (whose Pong counts as
/// hearing from the client). False when the stream should end.
pub async fn keepalive_beat(socket: &mut WebSocket, last_heard: Instant) -> bool {
    if last_heard.elapsed() > PEER_SILENCE_LIMIT {
        return false;
    }
    send_bounded(socket, Message::Text(KEEPALIVE_FRAME.into())).await
        && send_bounded(socket, Message::Ping(Default::default())).await
}

/// Whether an inbound read leaves the client connected. Any frame, a Pong
/// included, means the client is alive.
pub fn client_still_open(incoming: &Option<Result<Message, axum::Error>>) -> bool {
    !matches!(incoming, None | Some(Ok(Message::Close(_))) | Some(Err(_)))
}

/// Build a WebSocket close frame with the given code + reason.
pub fn close_frame(code: u16, reason: &str) -> CloseFrame {
    CloseFrame {
        code,
        reason: reason.to_string().into(),
    }
}

/// Stamped by the TCP edge on a relay-proxy WebSocket upgrade whose only
/// credential is a ticket the edge could not check, because the linked drone
/// minted it under its own key. A route that finds this on a request has an
/// unauthenticated caller until it has verified that ticket itself.
#[derive(Clone, Copy, Debug)]
pub struct DroneTicketUnverified;

/// The outcome of the WebSocket handshake auth decision.
pub enum WsAuth {
    /// Admit on the unpaired path or the `X-ADOS-Key` header path.
    AcceptPlain,
    /// Admit on a valid `ados-ws-ticket` (the browser ticket path).
    AcceptTicket,
    /// Reject: paired, off-box-credential-less, with no valid key or ticket.
    Reject,
}

/// Read the offered WebSocket subprotocols from the handshake headers. Values may
/// be split across multiple `Sec-WebSocket-Protocol` headers and/or comma-joined
/// within one; flatten both forms (the ticket itself carries no comma, so it
/// survives the split intact).
pub fn offered_subprotocols(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|raw| raw.split(','))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Pull the ticket value following the `ados-ws-ticket` marker in the offered
/// list (`["ados-ws-ticket", "<token>"]`).
pub fn extract_ticket(offered: &[String]) -> Option<&str> {
    let pos = offered.iter().position(|p| p == WS_TICKET_SUBPROTOCOL)?;
    offered.get(pos + 1).map(String::as_str)
}

/// Decide the handshake.
///
/// - **Unpaired:** the local operator and the first-boot lifelines are
///   admitted plainly. An operator-LAN caller, or a client of a network the
///   fleet's drones join, needs a ticket minted while unpaired, keyed by the
///   dashboard-PIN salt (the ticket route is PIN-gated for that caller), the
///   same bar every unpaired data route sets. A remote caller (a public-WAN
///   host, a tunnelled request) is refused.
/// - **Unreadable pairing state:** only the on-box operator. A corrupt
///   `pairing.json` may be a paired node's record on a failing card; reading
///   it as unpaired would open these streams to anyone.
/// - **Paired:** a valid credential in `X-ADOS-Key` (the pairing key or the
///   configured key) OR a valid, unspent ticket for `scope`.
///
/// `caller` is the class the TCP edge stamped; the Unix socket edge stamps
/// none and is the trusted on-box plane.
pub fn decide_ws_auth(
    state: &AppState,
    headers: &HeaderMap,
    scope: &str,
    caller: CallerClass,
) -> WsAuth {
    let pairing = state.pairing.current();
    let key = match pairing {
        Pairing::Unpaired => {
            return match caller {
                CallerClass::OnBox | CallerClass::Lifeline => WsAuth::AcceptPlain,
                CallerClass::OperatorLan | CallerClass::FleetHotspot => {
                    let issuer = state
                        .dashboard_pin
                        .salt()
                        .map(|salt| WsTicketIssuer::issuer_unpaired(&salt));
                    let offered = offered_subprotocols(headers);
                    match (issuer, extract_ticket(&offered)) {
                        (Some(issuer), Some(token))
                            if issuer.verify_once(token, scope, now_unix()).is_ok() =>
                        {
                            WsAuth::AcceptTicket
                        }
                        _ => WsAuth::Reject,
                    }
                }
                CallerClass::Remote => WsAuth::Reject,
            };
        }
        Pairing::Unreadable => {
            return if caller == CallerClass::OnBox {
                WsAuth::AcceptPlain
            } else {
                WsAuth::Reject
            };
        }
        Pairing::Paired(key) => key,
    };

    // A native client (the CLI, integration tests) sets the key on the handshake.
    let presented = headers.get("x-ados-key").and_then(|v| v.to_str().ok());
    if state.pairing.credential_valid(presented) {
        return WsAuth::AcceptPlain;
    }
    // A bad header still falls through to the ticket path.

    // A browser presents a single-use HMAC ticket through the subprotocol list.
    let offered = offered_subprotocols(headers);
    if let Some(token) = extract_ticket(&offered) {
        if WsTicketIssuer::from_api_key(&key)
            .verify_once(token, scope, now_unix())
            .is_ok()
        {
            return WsAuth::AcceptTicket;
        }
    }

    WsAuth::Reject
}

/// The caller class the TCP edge stamped, or the on-box class on the Unix
/// socket edge, which stamps none and is reachable only from the box itself.
pub fn caller_of(caller: Option<Extension<CallerClass>>) -> CallerClass {
    caller.map_or(CallerClass::OnBox, |Extension(c)| c)
}

/// Resolve the `on_upgrade` subprotocol selection from the auth outcome. Every
/// admitted handshake that offered the `ados-ws-ticket` marker gets it echoed,
/// whichever credential admitted it: a browser that offered subprotocols fails
/// a `101` that selects none (RFC 6455 §4.1), and a browser dialling with a
/// ticket may also carry a valid `X-ADOS-Key` (a header-injecting proxy or a
/// test harness) or be the unpaired on-box operator. A dial that offered no
/// subprotocol gets none.
pub fn upgrade_with(ws: WebSocketUpgrade, auth: WsAuth) -> Option<(WebSocketUpgrade, WsAuth)> {
    match auth {
        WsAuth::Reject => None,
        auth => Some((ws.protocols([WS_TICKET_SUBPROTOCOL]), auth)),
    }
}

/// The rejection an `on_upgrade` callback cannot express: when the handshake auth
/// fails we never call `on_upgrade`, so the HTTP response is a `401` with the
/// `{"detail"}` body (a browser reads a refused handshake either way; an HTTP
/// 401 carries a clear body).
pub fn ws_reject() -> Response {
    crate::routes::detail(
        StatusCode::UNAUTHORIZED,
        "Missing or invalid WebSocket credentials.",
    )
}
