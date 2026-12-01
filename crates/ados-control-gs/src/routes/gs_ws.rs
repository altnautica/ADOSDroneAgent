//! Ground-station WebSocket relays served natively by the front.
//!
//! These streams are upgraded past the HTTP auth edge, so each handler
//! enforces the agent's WebSocket auth contract itself through the shared
//! handshake decision ([`ados_control_core::routes::ws`]), and shares its
//! keepalive beat and bounded send.
//!
//! Every route is profile-gated: on a drone-profile node the handshake is
//! accepted briefly so a JSON error reaches the client, then closed, matching
//! the residual `1008` profile-mismatch posture.
//!
//! ## `/ws/uplink`
//!
//! Streams uplink-matrix change events. The uplink health loop runs in the
//! native `ados-net` daemon (the `ados-uplink-router` unit), which keeps the
//! active-uplink sentinel `/run/ados/uplink-active` current: present with the
//! selected uplink, unlinked when there is none. This handler polls that live
//! sentinel (it does not depend on the optional durable log store) and emits
//! when the snapshot changes. Each frame is the `{kind: "health_changed",
//! active_uplink, available, internet_reachable, data_cap_state, timestamp_ms,
//! stale}` shape the GCS consumes; `stale` is true unless the router unit is
//! confirmed running, because a stopped router leaves its last sentinel behind.
//!
//! ## Keepalive and bounded sends
//!
//! Every stream sends a `{"kind":"keepalive"}` text frame plus a WebSocket Ping
//! every 5 s, bounds each send by a timeout, and closes a client it has not
//! heard from (no Pong, no frame) for 30 s, so a client that vanished without a
//! FIN releases its task and its upstream subscription.
//!
//! ## `/pic/events`
//!
//! Relays the native PIC arbiter's transition stream. The `ados-pic` daemon owns
//! the arbiter and binds `/run/ados/pic.sock`; its `subscribe` op emits one
//! newline-JSON object per transition. This handler subscribes to that socket
//! and forwards each line verbatim as a WebSocket text frame.
//!
//! ## `/ws/buttons`
//!
//! Relays the front-panel button stream so a browser (the HDMI cockpit web app)
//! can be driven by the ground station's four GPIO buttons. The `ados-pic` daemon
//! owns the GPIO reader, classifies each press as short / long / cancel through
//! its shared classifier, and binds a dedicated `/run/ados/buttons.sock`; its
//! `subscribe` op emits one newline-JSON `{button, kind, action, timestamp_ms}`
//! object per press. This handler subscribes to that socket and forwards each
//! line verbatim as a WebSocket text frame — it re-derives no button semantics.
//!
//! ## `/ws/mesh`
//!
//! Fans two cross-process journals into one socket: the mesh-event journal
//! (`/run/ados/mesh-events.jsonl`, written by the native data-plane relay /
//! receiver loops, stamped `bus:"mesh"`) and the pairing-event journal
//! (`/run/ados/pair-events.jsonl`, mirrored by the field-pairing manager,
//! stamped `bus:"pair"`). Each line already carries the
//! `{bus, kind, timestamp_ms, payload}` envelope, so the handler follows both
//! files and forwards each well-formed line verbatim, the same fan the residual
//! `ws_mesh_events` did off the two in-process buses.

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::Instant;

use ados_control_core::routes::ws::{
    caller_of, client_still_open, close_frame, decide_ws_auth, keepalive_beat, keepalive_ticker,
    send_bounded, send_json, upgrade_with, ws_reject, WsAuth,
};
use ados_protocol::local_socket::UnixStream;
use ados_protocol::pairing_posture::CallerClass;

use ados_control_core::state::AppState;

mod mesh;
mod uplink;

pub use mesh::ws_mesh;
#[cfg(test)]
use mesh::*;
pub use uplink::ws_uplink;
#[cfg(test)]
use uplink::*;

/// The scope a `/ws/uplink` ticket must be minted for.
const SCOPE_UPLINK_EVENTS: &str = "gs.uplink_events";

/// The scope a `/pic/events` ticket must be minted for.
const SCOPE_PIC_EVENTS: &str = "gs.pic_events";

/// The scope a `/ws/buttons` ticket must be minted for.
const SCOPE_BUTTON_EVENTS: &str = "gs.button_events";

/// The scope a `/ws/mesh` ticket must be minted for.
const SCOPE_MESH_EVENTS: &str = "gs.mesh_events";

/// How often the uplink stream re-reads the active-uplink sentinel. The router
/// rewrites it only on a change, so a short poll keeps latency low for the cost
/// of one small tmpfs read.
const UPLINK_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How often the uplink stream re-asks systemd whether the router unit runs. The
/// answer only drives the `stale` flag, so it need not cost a process spawn on
/// every sentinel poll.
const ROUTER_RECHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The unit that runs the uplink router and so owns the sentinel.
const UPLINK_ROUTER_UNIT: &str = "ados-uplink-router.service";

/// How long to sleep between journal polls for the mesh stream when neither
/// journal has a new line. Both journals are append-only and low-rate, so a
/// short poll keeps latency low without busy-waiting.
const MESH_POLL_INTERVAL: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------------------
// /pic/events
// ---------------------------------------------------------------------------

/// The `/pic/events` upgrade entry point. Resolves the handshake auth and the
/// profile gate, then relays the PIC arbiter's subscribe stream on the socket.
pub async fn ws_pic_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    caller: Option<Extension<CallerClass>>,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = decide_ws_auth(&state, &headers, SCOPE_PIC_EVENTS, caller_of(caller));
    let Some((ws, auth)) = upgrade_with(ws, auth) else {
        return ws_reject();
    };
    ws.on_upgrade(move |socket| pic_loop(socket, state, auth))
}

/// Relay the native arbiter's transition stream: profile-gate after accept, then
/// forward the PIC control socket's subscribe stream.
async fn pic_loop(socket: WebSocket, state: AppState, _auth: WsAuth) {
    relay_subscription(socket, &state, "pic.sock", "E_PIC_BUS_UNAVAILABLE").await;
}

/// Open `<run dir>/<sock_name>`, send `{"op":"subscribe"}`, and forward each
/// well-formed newline-JSON object verbatim as a text frame, with the keepalive
/// beat, until either side ends. A wrong-profile node closes 1008; an
/// unreachable socket reports `unavailable_code` and closes.
async fn relay_subscription(
    mut socket: WebSocket,
    state: &AppState,
    sock_name: &str,
    unavailable_code: &str,
) {
    if !ados_control_core::routes::gate::is_ground_station(state) {
        close_profile_mismatch(&mut socket).await;
        return;
    }

    let stream = match UnixStream::connect(state.paths.run_dir.join(sock_name)).await {
        Ok(s) => s,
        Err(exc) => {
            // Report the unavailable bus, then close.
            let body = json!({
                "event": "error",
                "code": unavailable_code,
                "message": exc.to_string(),
            });
            if send_json(&mut socket, &body).await {
                let _ = send_bounded(&mut socket, Message::Close(None)).await;
            }
            return;
        }
    };

    let (read_half, mut write_half) = stream.into_split();
    if write_half
        .write_all(b"{\"op\":\"subscribe\"}\n")
        .await
        .is_err()
        || write_half.flush().await.is_err()
    {
        return;
    }

    let mut lines = BufReader::new(read_half).lines();
    let mut keepalive = keepalive_ticker();
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else {
                    return; // the daemon socket closed
                };
                // Forward only well-formed JSON; a blank or malformed line is
                // dropped.
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if !send_json(&mut socket, &event).await {
                    return;
                }
            }
            incoming = socket.recv() => {
                if !client_still_open(&incoming) {
                    return;
                }
                last_heard = Instant::now();
            }
            _ = keepalive.tick() => {
                if !keepalive_beat(&mut socket, last_heard).await {
                    return;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// /ws/buttons
// ---------------------------------------------------------------------------

/// The `/ws/buttons` upgrade entry point. Resolves the handshake auth and the
/// profile gate, then relays the front-panel button stream on the socket.
pub async fn ws_buttons(
    State(state): State<AppState>,
    headers: HeaderMap,
    caller: Option<Extension<CallerClass>>,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = decide_ws_auth(&state, &headers, SCOPE_BUTTON_EVENTS, caller_of(caller));
    let Some((ws, auth)) = upgrade_with(ws, auth) else {
        return ws_reject();
    };
    ws.on_upgrade(move |socket| buttons_loop(socket, state, auth))
}

/// Relay the button fanout stream: profile-gate after accept, then forward the
/// button socket's subscribe stream. The `ados-pic` reader is the single source
/// of the short/long/cancel classification + the config mapping, so this
/// forwards the already-classified events untouched.
async fn buttons_loop(socket: WebSocket, state: AppState, _auth: WsAuth) {
    relay_subscription(socket, &state, "buttons.sock", "E_BUTTON_BUS_UNAVAILABLE").await;
}

// ---------------------------------------------------------------------------
// Shared seams.
// ---------------------------------------------------------------------------

/// Close a stream opened on a node that is not a ground station: 1008 after
/// accept, so the client reads the reason.
async fn close_profile_mismatch(socket: &mut WebSocket) {
    let _ = send_bounded(
        socket,
        Message::Close(Some(close_frame(1008, "E_PROFILE_MISMATCH"))),
    )
    .await;
}

#[cfg(test)]
mod tests;
