//! Every drone's detections on one WebSocket.
//!
//! `WS /fleet/detections/ws` (ticket scope `vision.detections`) sends
//! `{"batch": <the drone's own batch>, "device_id": "<id>"}` for each batch any
//! drone publishes, with the shared keepalive beat.
//!
//! Nothing is asked of any drone until somebody listens. While at least one
//! client is connected, [`upstream`] holds one connection to each drone on the
//! hotspot, reads the batches the radio drones send from the receive plane, and
//! holds the lease that makes each drone's detector run. When the last client
//! leaves, the connections close and the leases are given back.
//!
//! A client that reads too slowly misses the oldest batches; it never holds
//! the drones or the other clients back.

use std::collections::HashMap;

use ados_control_core::routes::gate::is_ground_station;
use ados_control_core::routes::ws::{
    caller_of, client_still_open, close_frame, decide_ws_auth, keepalive_beat, keepalive_ticker,
    send_bounded, upgrade_with, ws_reject,
};
use ados_control_core::state::AppState;
use ados_protocol::pairing_posture::CallerClass;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::HeaderMap;
use axum::response::Response;
use parking_lot::Mutex;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};

use super::gs_fleet_members::fleet_control;

mod lease;
mod radio;
pub mod upstream;

/// The ticket scope the stream requires, the one a drone's own stream takes.
const SCOPE: &str = "vision.detections";

/// Batches a slow client may fall behind before it loses the oldest: about a
/// second of a full fleet at ten batches a second each.
const BACKLOG: usize = 256;

/// The link a drone's batches arrive by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    Hotspot,
    Radio,
}

/// One drone being listened to.
#[derive(Debug)]
struct Source {
    via: Via,
    batches: u64,
}

/// Where every drone's batches meet every client.
pub struct DetectionHub {
    frames: broadcast::Sender<Utf8Bytes>,
    clients: watch::Sender<usize>,
    sources: Mutex<HashMap<String, Source>>,
}

impl Default for DetectionHub {
    fn default() -> Self {
        Self {
            frames: broadcast::Sender::new(BACKLOG),
            clients: watch::Sender::new(0),
            sources: Mutex::default(),
        }
    }
}

/// One client's place in the hub; dropping it leaves.
struct Listener<'a> {
    frames: broadcast::Receiver<Utf8Bytes>,
    hub: &'a DetectionHub,
}

impl Drop for Listener<'_> {
    fn drop(&mut self) {
        self.hub.clients.send_modify(|n| *n -= 1);
    }
}

impl DetectionHub {
    fn listen(&self) -> Listener<'_> {
        let frames = self.frames.subscribe();
        self.clients.send_modify(|n| *n += 1);
        Listener { frames, hub: self }
    }

    /// How many batches each drone being listened to has sent. A drone nobody
    /// hears is not in it, so its rate reads as unknown and not as zero.
    pub(crate) fn totals(&self) -> HashMap<String, u64> {
        let sources = self.sources.lock();
        sources
            .iter()
            .map(|(id, source)| (id.clone(), source.batches))
            .collect()
    }

    /// `device_id` is being heard over the hotspot.
    fn open(&self, device_id: &str) {
        let mut sources = self.sources.lock();
        if sources.get(device_id).map(|s| s.via) != Some(Via::Hotspot) {
            let source = Source {
                via: Via::Hotspot,
                batches: 0,
            };
            sources.insert(device_id.to_string(), source);
        }
    }

    /// Nothing more comes from the drones heard by `via` that `ended` names.
    fn close(&self, via: Via, ended: impl Fn(&str) -> bool) {
        self.sources
            .lock()
            .retain(|id, source| source.via != via || !ended(id));
    }

    /// Hand on one batch, already JSON, as the drone sent it. A radio batch of
    /// a drone heard over the hotspot is one its other stream carried already.
    fn batch(&self, device_id: &str, via: Via, batch: &str) {
        {
            let mut sources = self.sources.lock();
            let source = sources
                .entry(device_id.to_string())
                .or_insert(Source { via, batches: 0 });
            if source.via != via {
                return;
            }
            source.batches += 1;
        }
        let id = serde_json::Value::from(device_id);
        let frame = format!(r#"{{"batch":{batch},"device_id":{id}}}"#);
        // An error only means that no client is connected.
        let _ = self.frames.send(frame.into());
    }
}

/// `WS /api/v1/ground-station/fleet/detections/ws`.
pub async fn ws_detections(
    State(state): State<AppState>,
    headers: HeaderMap,
    caller: Option<Extension<CallerClass>>,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = decide_ws_auth(&state, &headers, SCOPE, caller_of(caller));
    let Some((ws, _auth)) = upgrade_with(ws, auth) else {
        return ws_reject();
    };
    ws.on_upgrade(move |mut socket| async move {
        if is_ground_station(&state) {
            serve(socket, &fleet_control().detections).await;
        } else {
            let close = close_frame(1008, "E_PROFILE_MISMATCH");
            let _ = send_bounded(&mut socket, Message::Close(Some(close))).await;
        }
    })
}

/// Send every batch until the client goes. Its own frames are read only to
/// know that it is there.
async fn serve(mut socket: WebSocket, hub: &DetectionHub) {
    let mut listener = hub.listen();
    let mut keepalive = keepalive_ticker();
    let mut last_heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            frame = listener.frames.recv() => match frame {
                Ok(frame) => {
                    if !send_bounded(&mut socket, Message::Text(frame)).await {
                        return;
                    }
                }
                // The oldest batches are gone; the next one is newer.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
            incoming = socket.recv() => {
                if !client_still_open(&incoming) {
                    return;
                }
                last_heard = tokio::time::Instant::now();
            }
            _ = keepalive.tick() => {
                if !keepalive_beat(&mut socket, last_heard).await {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "gs_fleet_detections/tests.rs"]
mod tests;
