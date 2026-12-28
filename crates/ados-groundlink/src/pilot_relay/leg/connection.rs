//! The task that dials one drone's pilot stream, writes what waits for it and
//! reads what it says.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ados_fleet_link::{Dial, LinkError, Peer, Socket, Station};
use ados_link_model::link_choice::WIFI_ASK_AFTER;
use ados_protocol::pilot::{self, ActionResult};
use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use tokio::time::{timeout, Instant};
use tokio_tungstenite::tungstenite::Message;

use super::{Asked, Shared};
use crate::aux_consumer::AuxCounters;
use crate::pilot_relay::roster::{Heard, Link};

/// A drone silent for this long is dialled afresh, also while there is no radio
/// to take it over.
const SILENCE_LIMIT: Duration = Duration::from_millis(1500);
/// A frame the socket does not take in this long ends the connection.
const WRITE_DEADLINE: Duration = Duration::from_millis(200);
/// Sent bytes the drone does not acknowledge in this long end the connection.
#[cfg(target_os = "linux")]
const ACK_DEADLINE: Duration = Duration::from_millis(400);
/// The fixed pause between attempts to open a wanted leg.
const RETRY: Duration = Duration::from_secs(2);
const DIAL_DEADLINE: Duration = Duration::from_secs(2);
/// How often an open leg checks that it is still answered and still wanted.
const CHECK: Duration = Duration::from_millis(50);
/// The largest message taken from a drone; its state is a hundredth of it.
const MAX_MESSAGE: usize = 256 * 1024;
const READ_BUFFER: usize = 16 * 1024;

/// A `pilot.v1` body as the JSON text the drone's stream takes.
pub(super) fn to_json(body: &[u8]) -> Option<String> {
    let (_, value) = pilot::peek_op(body).ok()?;
    serde_json::to_string(&value).ok()
}

/// Why a connection ended.
#[derive(Debug)]
enum End {
    /// Nobody wants the drone any more.
    Idle,
    Lost(&'static str),
}

/// The task's side of the leg.
pub(super) struct Connection {
    pub(super) slot: u8,
    pub(super) at: SocketAddr,
    pub(super) key: String,
    pub(super) states: broadcast::Sender<Heard>,
    pub(super) counters: AuxCounters,
    pub(super) shared: Arc<Shared>,
}

impl Connection {
    pub(super) async fn run(self) {
        let station = Station::default();
        let drone = Peer::new(self.at, &self.key);
        // Said once per outage: the leg is dialled again every two seconds.
        let mut failing = false;
        loop {
            while !self.shared.wanted() {
                self.shared.wake.notified().await;
            }
            match dial(&station, &drone).await {
                Ok(ws) => {
                    // A loss of the connection before this one is not one of this.
                    let _ = self.shared.lost.notified().now_or_never();
                    let mut asked = Vec::new();
                    let end = self.pump(ws, &mut failing, &mut asked).await;
                    // The drone may have them, and their answers are lost.
                    for a in asked {
                        a.answer(Err(pilot::DELIVERY_UNKNOWN.to_owned()));
                    }
                    self.shared.close(matches!(end, End::Idle));
                    match end {
                        End::Idle => {
                            tracing::info!(slot = self.slot, "pilot_leg_closed");
                            continue;
                        }
                        End::Lost(why) if !failing => {
                            tracing::warn!(slot = self.slot, why, "pilot_leg_lost");
                            failing = true;
                        }
                        End::Lost(_) => {}
                    }
                }
                Err(why) => {
                    if !failing {
                        tracing::warn!(slot = self.slot, %why, "pilot_leg_not_opened");
                        failing = true;
                    }
                }
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    /// Serve one connection until it ends. `asked` holds the actions the drone was
    /// sent and has not answered.
    async fn pump(&self, mut ws: Socket, failing: &mut bool, asked: &mut Vec<Asked>) -> End {
        let mut check = tokio::time::interval(CHECK);
        let (mut spoke, mut pinged) = (Instant::now(), None::<Instant>);
        loop {
            tokio::select! {
                msg = ws.next() => {
                    let text = match msg {
                        Some(Ok(Message::Text(t))) => Some(t),
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return End::Lost("closed"),
                        Some(Ok(_)) => None,
                    };
                    let frame = text.and_then(|t| serde_json::from_str::<Value>(&t).ok());
                    if frame.as_ref().is_some_and(|f| f["kind"] == "error") {
                        return End::Lost("the drone's pilot is not running");
                    }
                    spoke = Instant::now();
                    // Its first words open the leg; an answered ping only keeps
                    // it open.
                    if frame.is_some() || self.shared.state().open {
                        let first = self.shared.note_heard();
                        if first {
                            *failing = false;
                            tracing::info!(slot = self.slot, "pilot_leg_open");
                        }
                    }
                    if let Some(frame) = frame {
                        self.take(frame, asked);
                    }
                }
                () = self.shared.wake.notified() => {}
                () = self.shared.lost.notified() => return End::Lost("the radio took over"),
                _ = check.tick() => {
                    if spoke.elapsed() >= SILENCE_LIMIT {
                        return End::Lost("silent");
                    }
                    if !self.shared.wanted() {
                        return End::Idle;
                    }
                    asked.retain(|a| !a.abandoned());
                }
            }
            let mut write = async |message| match timeout(WRITE_DEADLINE, ws.send(message)).await {
                Ok(Ok(())) => None,
                Ok(Err(_)) => Some(End::Lost("closed")),
                Err(_) => Some(End::Lost("the socket takes no more")),
            };
            while let Some(item) = self.shared.next(&self.counters) {
                let Some(text) = to_json(&item.body) else {
                    self.counters.note_pilot_frames_unsent(1);
                    continue;
                };
                asked.extend(item.asked);
                if let Some(end) = write(Message::text(text)).await {
                    self.counters.note_pilot_frames_unsent(1);
                    return end;
                }
            }
            let ask = |at: Instant| at.elapsed() >= WIFI_ASK_AFTER;
            if ask(spoke) && pinged.is_none_or(ask) {
                pinged = Some(Instant::now());
                if let Some(end) = write(Message::Ping(Bytes::new())).await {
                    return end;
                }
            }
        }
    }

    /// One message from the drone: a state for the subscribers, or the answer
    /// to an action.
    fn take(&self, mut frame: Value, asked: &mut Vec<Asked>) {
        if frame["kind"] == "action_result" {
            let Ok(result) = serde_json::from_value::<ActionResult>(frame) else {
                return;
            };
            if let Some(i) = asked
                .iter()
                .position(|a| a.id == result.id && a.name == result.name)
            {
                let _ = asked.remove(i).reply.send(result);
            }
            return;
        }
        if frame["kind"] != "pilot" || self.states.receiver_count() == 0 {
            return;
        }
        if let Ok(body) = pilot::encode_op("state", &frame["data"].take()) {
            let _ = self.states.send(Heard {
                slot: self.slot,
                link: Link::Hotspot,
                body: Bytes::from(body),
            });
        }
    }
}

/// Open the drone's pilot stream, on which each side has proven that it holds
/// the drone's key and signs what it sends.
async fn dial(station: &Station, drone: &Peer) -> Result<Socket, LinkError> {
    let dial = Dial {
        path: "/api/v1/pilot/stream",
        max_message: MAX_MESSAGE,
        read_buffer: READ_BUFFER,
        prepare: set_socket,
        timeout: DIAL_DEADLINE,
    };
    station.dial(drone, dial).await
}

/// Sticks go out at once, and a connection that ends takes its unsent bytes
/// with it.
fn set_socket(tcp: &TcpStream) -> std::io::Result<()> {
    tcp.set_nodelay(true)?;
    let sock = socket2::SockRef::from(tcp);
    sock.set_linger(Some(Duration::ZERO))?;
    #[cfg(target_os = "linux")]
    sock.set_tcp_user_timeout(Some(ACK_DEADLINE))?;
    Ok(())
}
