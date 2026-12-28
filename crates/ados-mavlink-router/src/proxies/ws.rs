//! The WebSocket proxy.
//!
//! A client is pinged every [`PING_INTERVAL`], dropped after [`SILENCE_LIMIT`]
//! without a Pong or any other frame, and dropped when it does not take a
//! frame within [`SEND_TIMEOUT`], so one that vanished without closing releases
//! its task and its subscriptions.

use ados_protocol::aux_mux::DroneAddress;
use tokio::time::{Instant as TokioInstant, MissedTickBehavior};

use super::*;

/// How often each client is pinged.
pub(super) const PING_INTERVAL: Duration = Duration::from_secs(5);
/// A client silent this long (six unanswered pings) is gone.
pub(super) const SILENCE_LIMIT: Duration = Duration::from_secs(30);
/// The longest one frame may take to leave.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// A WebSocket session's admission inputs, kept for the periodic re-check.
pub(super) struct WsSession {
    pub(super) arrival: Arrival,
    pub(super) caller: CallerClass,
    pub(super) key: Option<String>,
    pub(super) ticket_posture: Option<Pairing>,
}

/// Pull the ticket value that follows the `ados-ws-ticket` marker in the offered
/// subprotocol list (`["ados-ws-ticket", "<token>"]`). The token itself is
/// pipe-delimited and carries no commas, so it survives the comma-split of the
/// `Sec-WebSocket-Protocol` header intact.
pub(super) fn extract_ticket(offered: &[String]) -> Option<&str> {
    let pos = offered.iter().position(|p| p == WS_TICKET_SUBPROTOCOL)?;
    offered.get(pos + 1).map(String::as_str)
}

/// Parse the offered WebSocket subprotocols from the handshake headers. Values
/// may be split across multiple `Sec-WebSocket-Protocol` headers and/or
/// comma-joined within one; flatten both forms.
pub(super) fn offered_subprotocols(
    headers: &tokio_tungstenite::tungstenite::http::HeaderMap,
) -> Vec<String> {
    headers
        .get_all(SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|raw| raw.split(','))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// The WebSocket limits: messages and frames capped at
/// [`edge::WS_MAX_MESSAGE`], so an admitted client cannot make the router
/// buffer tens of megabytes per socket for writes the FC path would refuse.
pub(super) fn ws_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(edge::WS_MAX_MESSAGE))
        .max_frame_size(Some(edge::WS_MAX_MESSAGE))
}

/// WebSocket MAVLink proxy. Binds `<bind_addr>:<port>` ([`ws_bind_addr`],
/// retrying like [`run_tcp_proxy`]) and bridges binary WebSocket frames to/from
/// the FC, the way a browser GCS connects. Text/ping frames are ignored; only
/// binary frames carry MAVLink.
///
/// `auth` gates the handshake by the agent's pairing posture (see
/// [`WsProxyAuth`]). A client may name one drone of the fleet on the URL (see
/// [`one_drone`]).
pub async fn run_ws_proxy(
    fc: Arc<FcConnection>,
    bind_addr: &str,
    port: u16,
    auth: WsProxyAuth,
    listening: ListenFlag,
    cancel: Shutdown,
) {
    let bound = bind_until(
        &cancel,
        || TcpListener::bind((bind_addr, port)),
        |e| tracing::warn!(bind_addr, port, error = %e, "ws_proxy_bind_failed"),
    )
    .await;
    let Some(listener) = bound else {
        return;
    };
    let _listening = ListeningGuard::new(&listening);
    tracing::info!(
        bind_addr,
        port,
        enforce_auth = auth.enforce,
        "ws_proxy_listening"
    );
    let mut accept_errors = AcceptErrors::default();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, addr)) => {
                    tokio::spawn(handle_ws_client(fc.clone(), stream, addr, auth.clone()));
                }
                Err(e) => {
                    accept_errors.on_error(port, &e).await;
                }
            },
            _ = cancel.wait() => return,
        }
    }
}

/// The handshake-inspection result computed in the `accept_hdr_async` callback
/// and acted on after the handshake completes.
pub(super) struct HandshakeDecision {
    pub(super) admit: bool,
    pub(super) access: Access,
    pub(super) session: WsSession,
    /// The one drone the client asked for.
    pub(super) drone: Option<DroneAddress>,
}

// The handshake-rejection callback returns the WebSocket library's
// `ErrorResponse` (an `http::Response<Option<String>>`), whose size the callback
// signature fixes; it cannot be boxed without changing the upstream contract, so
// the large-Err lint is allowed for this one site.
#[allow(clippy::result_large_err)]
pub(super) async fn handle_ws_client(
    fc: Arc<FcConnection>,
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    auth: WsProxyAuth,
) {
    // Refuse a handshake addressed to a name that is not this node's, classify
    // the caller from how it arrived and the handshake headers, resolve the
    // posture, and (with enforcement on) reject an unauthorized connection at
    // the handshake. With enforcement off the callback admits every caller; the
    // log happens after the handshake from the captured decision.
    let arrival = Arrival::new(peer, stream.local_addr().ok());
    // Frames are small and time-critical: never hold one back for an ACK.
    let _ = stream.set_nodelay(true);
    let fleet = fc.fleet().await;
    let callback_fleet = fleet.clone();
    let decision: Arc<StdMutex<Option<HandshakeDecision>>> = Arc::new(StdMutex::new(None));
    let callback_decision = decision.clone();
    let callback_auth = auth.clone();
    let (stream, line) = LinkStream::drone(stream);
    let ws = tokio_tungstenite::accept_hdr_async_with_config(
        stream,
        move |req: &HandshakeRequest, mut response: HandshakeResponse| {
            if !handshake_host_accepted(&arrival, req.headers()) {
                tracing::warn!(
                    peer = %peer,
                    host = ?req.headers().get(HOST),
                    "ws_proxy_foreign_host_refused"
                );
                let mut err = ErrorResponse::new(Some(
                    "This name does not belong to this device. Use its IP address, its .local name or its tailnet name."
                        .to_string(),
                ));
                *err.status_mut() = StatusCode::MISDIRECTED_REQUEST;
                return Err(err);
            }
            // The ground station shows that it holds the pairing key instead of
            // sending it. It is answered with the drone's proof, and everything
            // after the handshake is signed both ways.
            let mut headers = Cow::Borrowed(req.headers());
            let mut admission = None;
            if let Some(key) = callback_auth.station_key(req.headers()) {
                let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
                let gate = &callback_auth.station;
                match gate.check(&key, req.method(), path, req.headers()) {
                    Ok(shown) if shown.act() == Act::Do => {
                        if let Ok(key) = HeaderValue::from_str(&key) {
                            headers.to_mut().insert(WS_KEY_HEADER, key);
                        }
                        admission = Some(shown);
                    }
                    Ok(shown) => admission = Some(shown),
                    Err(challenge) => {
                        let why = "The ground station's ticket is not valid here.";
                        return Err(refuse(challenge, Some(why.to_string())));
                    }
                }
            }
            let (admit, access) = callback_auth.handshake_decision(&arrival, &headers);
            let session = callback_auth.ws_session(&arrival, &headers, access);
            // Only a caller that passed learns which drones are here.
            let drone = if admit {
                let own = ados_protocol::identity::device_id(None);
                let fleet = callback_fleet.as_deref();
                match one_drone::requested(req.uri().query(), fleet, &own) {
                    Ok(drone) => drone,
                    Err((status, why)) => {
                        let mut err = ErrorResponse::new(Some(why.to_string()));
                        *err.status_mut() = status;
                        return Err(err);
                    }
                }
            } else {
                None
            };
            *callback_decision.lock().unwrap_or_else(|p| p.into_inner()) = Some(HandshakeDecision {
                admit,
                access,
                session,
                drone,
            });
            if admit {
                // If the client offered the ticket subprotocol, the server MUST
                // select one of the offered subprotocols (RFC 6455 §4.2.2) or a
                // browser handshake fails — echo the marker back. We never echo
                // the token itself, only the marker.
                if offered_subprotocols(req.headers())
                    .iter()
                    .any(|p| p == WS_TICKET_SUBPROTOCOL)
                {
                    response.headers_mut().insert(
                        SEC_WEBSOCKET_PROTOCOL,
                        HeaderValue::from_static(WS_TICKET_SUBPROTOCOL),
                    );
                }
                if let Some(admission) = admission {
                    let gate = &callback_auth.station;
                    if !admission.switch(gate, &line, response.headers_mut()) {
                        let why = "A stream is opened on a connection of its own.";
                        return Err(refuse(None, Some(why.to_string())));
                    }
                }
                Ok(response)
            } else if callback_auth.current() == Pairing::Unpaired {
                // The same refusal the HTTP edge gives an unpaired node's
                // non-lifeline caller: there is no key it could have sent.
                let mut err = ErrorResponse::new(Some(
                    "This device is not paired yet. Pair it first, or reach it over its USB connection, or its hotspot if no drones join over it."
                        .to_string(),
                ));
                *err.status_mut() = StatusCode::FORBIDDEN;
                Err(err)
            } else {
                let mut err = ErrorResponse::new(Some(
                    "Missing X-ADOS-Key header. This agent is paired and requires authentication."
                        .to_string(),
                ));
                *err.status_mut() = StatusCode::UNAUTHORIZED;
                err.headers_mut()
                    .insert("x-ados-auth", HeaderValue::from_static("required"));
                Err(err)
            }
        },
        Some(ws_config()),
    )
    .await;

    // Surface the posture decision regardless of admit/reject, so the
    // observe-only stage produces the same audit signal a bench session uses
    // before flipping enforcement on.
    // Carried into the send path so the relay fallback can record when the
    // bytes it radiates came from a caller that did not clear the gate.
    let mut ws_origin = ClientOrigin::Trusted;
    let mut session = None;
    let mut drone = None;
    if let Some(d) = decision.lock().unwrap_or_else(|p| p.into_inner()).take() {
        ws_origin = origin_of(d.access);
        session = Some(d.session);
        drone = d.drone;
        if d.access == Access::Unauthorized {
            tracing::warn!(
                peer = %peer,
                enforce_auth = auth.enforce,
                admitted = d.admit,
                "ws_proxy_unauthorized"
            );
        }
    }

    let ws = match ws {
        Ok(w) => w,
        // A rejected handshake (enforcement on) or a malformed one both land
        // here; the rejection already wrote the 401 response.
        Err(_) => return,
    };
    let (mut write, mut read) = ws.split();
    let (mut rx, route_ep) = fc.routes().client_feed("ws", fc.subscribe());
    let mut raw_rx = fc.subscribe_raw();
    let lagged = fc.lagged().clone();
    let shown = drone.map(|d| d.slot);

    // FC -> client (binary frames), and the pings.
    let mut writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval_at(TokioInstant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            // Forward whichever lane produces bytes: the MAVLink frame lane for a
            // MAVLink FC, the raw byte lane for an MSP FC. Exactly one lane is
            // populated for a given FC, so there is no duplication.
            let msg = tokio::select! {
                r = rx.recv() => match r {
                    Ok(frame) => {
                        if shown.is_some() && frame.slot != shown {
                            continue;
                        }
                        Message::Binary(frame.bytes)
                    }
                    Err(RecvError::Lagged(n)) => {
                        lagged.add(Edge::Ws, n);
                        continue;
                    }
                    Err(RecvError::Closed) => break,
                },
                r = raw_rx.recv() => match r {
                    Ok(raw) => Message::Binary(raw),
                    Err(RecvError::Lagged(n)) => {
                        lagged.add(Edge::Ws, n);
                        continue;
                    }
                    Err(RecvError::Closed) => break,
                },
                _ = ping.tick() => Message::Ping(bytes::Bytes::new()),
            };
            let sent = tokio::time::timeout(SEND_TIMEOUT, write.send(msg)).await;
            if !matches!(sent, Ok(Ok(()))) {
                break;
            }
        }
    });

    // client -> FC (binary frames only; ignore text/ping/pong), whole MAVLink
    // frames only. A message over the size cap ends the stream with an error.
    // The admission is re-checked every `AUTH_RECHECK`, so a pair, unpair or
    // key rotation closes a session that no longer passes.
    let mut framer = ClientFramer::default();
    let link = crate::follow_beacon::LinkId::Ws(crate::follow_beacon::LinkId::next_serial());
    let mut recheck = recheck_interval();
    let mut last_heard = TokioInstant::now();
    loop {
        tokio::select! {
            msg = read.next() => match msg {
                Some(Ok(Message::Binary(data))) => {
                    last_heard = TokioInstant::now();
                    let client = ClientLink {
                        edge: Edge::Ws,
                        origin: ws_origin,
                        ep: route_ep.as_ref(),
                        id: link,
                        drone,
                    };
                    forward_client_bytes(&fc, &mut framer, &data, client).await
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => last_heard = TokioInstant::now(),
            },
            // The client stopped taking frames.
            _ = &mut writer => break,
            _ = recheck.tick() => {
                if last_heard.elapsed() >= SILENCE_LIMIT {
                    tracing::info!(peer = %peer, "ws_proxy_client_silent");
                    break;
                }
                // Removed, or its slot is another drone's by now.
                let gone = |d| !fleet.as_ref().is_some_and(|f| f.has(d));
                if drone.is_some_and(gone) {
                    tracing::info!(peer = %peer, "ws_proxy_drone_left_the_fleet");
                    break;
                }
                if session.as_ref().is_some_and(|s| !auth.ws_still_admitted(s)) {
                    tracing::warn!(peer = %peer, "ws_proxy_session_revoked");
                    break;
                }
            }
        }
    }
    writer.abort();
    if let Some(ep) = &route_ep {
        fc.routes().retire(ep);
    }
}
