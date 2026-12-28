//! One drone's MAVLink link over the hotspot: dial the drone's MAVLink
//! WebSocket, publish what it sends, send what is queued for it.
//!
//! Each link is its own task with its own queue, and nothing a drone does or
//! fails to do is waited on by another link. A link that closes or falls silent
//! is dialled again every [`RETRY_INTERVAL`], for as long as the drone is in the
//! registry.
//!
//! ## Losing Wi-Fi
//!
//! Which link carries the drone's commands is [`LinkChoice`]'s rule. This side
//! of it keeps a command from being sent twice, or late, across a change:
//!
//! - A drone silent for [`WIFI_ASK_AFTER`] is pinged, and nothing is written to
//!   it until it answers. A frame given to the kernel is out of reach: it
//!   arrives whenever Wi-Fi does.
//! - So a connection on which something was written and nothing heard for
//!   [`WIFI_LOST_AFTER`] is reset, radio or no radio, which throws away what the
//!   kernel still held. On Linux it also ends when the drone does not
//!   acknowledge what it was sent, which covers a link that is lost in one
//!   direction only.
//! - When Wi-Fi is lost and the radio takes over, the commands still waiting go
//!   there and the connection is reset too.
//! - When Wi-Fi takes over again the first frame waits [`OVERTAKE_GUARD`], so
//!   it does not overtake what the radio is still sending.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use ados_fleet_link::{Dial, LinkError, Peer, Socket, Station};
use ados_link_model::fleet_members::Bearer as Carrier;
use ados_link_model::link_choice::{
    Heard, LinkChoice, Sight, Why, RADIO_HEARD_FOR, WIFI_ASK_AFTER, WIFI_LOST_AFTER,
};
use ados_protocol::mavlink::Frames;
use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::{timeout, Instant};
use tokio_tungstenite::tungstenite::Message;

use super::queue::LinkQueue;
use super::{Bearer, Dedupe, Ground};
use crate::connection::locked;
use crate::frame_ingest;

/// How long after a failed dial, or a link that did not last, it is dialled
/// again. One that held longer than this is dialled again at once.
const RETRY_INTERVAL: Duration = Duration::from_secs(3);
/// The longest a dial may take.
const DIAL_TIMEOUT: Duration = Duration::from_secs(3);
/// Sent bytes the drone does not acknowledge in this long end the connection.
#[cfg(target_os = "linux")]
const ACK_DEADLINE: Duration = Duration::from_millis(400);
/// How often an open link checks that nothing written waits for a lost drone.
const CHECK: Duration = Duration::from_millis(50);
/// A drone that sent nothing for this long is dialled afresh, also while there
/// is no radio to take it over.
const SILENCE_LIMIT: Duration = Duration::from_secs(5);
/// The longest one write may take to leave.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the first frame waits when Wi-Fi takes a drone back: the uplink's
/// batching and what a frame takes on the air.
const OVERTAKE_GUARD: Duration = Duration::from_millis(100);
/// Largest message taken from a drone. It sends one frame per message.
const MAX_MESSAGE: usize = 64 * 1024;
/// Read buffer per link. The library's default is eight times this, allocated
/// up front for each of two dozen drones.
const READ_BUFFER: usize = 16 * 1024;

/// Where a drone serves its MAVLink WebSocket, and its key.
#[derive(Clone)]
pub(super) struct Endpoint {
    pub(super) mavlink: SocketAddr,
    pub(super) api_key: String,
}

/// When the drone was heard here, and what that made of it.
#[derive(Default)]
struct State {
    heard: Heard,
    choice: LinkChoice,
    /// Nothing is written before this.
    hold_until: Option<Instant>,
    /// When the first frame since the drone was last heard was written.
    unanswered: Option<Instant>,
}

/// One drone's link, shared by its task and the uplink router.
pub(super) struct Link {
    slot: u8,
    endpoint: Endpoint,
    pub(super) queue: LinkQueue,
    connected: AtomicBool,
    state: Mutex<State>,
    /// The drone answered after a silence.
    answered: Notify,
    /// The radio took the drone over from a lost link.
    lost: Notify,
    frames_in: AtomicU64,
    duplicates: AtomicU64,
}

impl Link {
    pub(super) fn new(slot: u8, endpoint: Endpoint) -> Self {
        Self {
            slot,
            endpoint,
            queue: LinkQueue::default(),
            connected: AtomicBool::new(false),
            state: Mutex::default(),
            answered: Notify::new(),
            lost: Notify::new(),
            frames_in: AtomicU64::new(0),
            duplicates: AtomicU64::new(0),
        }
    }

    pub(super) fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn set_connected_for_test(&self, connected: bool) {
        self.connected.store(connected, Ordering::Relaxed);
    }

    /// One message from the drone, as the connection takes it.
    #[cfg(test)]
    pub(super) fn message_for_test(&self, ground: &Ground, message: &Bytes) {
        self.note_heard();
        self.receive(ground, message);
    }

    /// Something came from the drone.
    fn note_heard(&self) {
        let now = Instant::now().into_std();
        let mut state = locked(&self.state);
        let answered = !state.heard.prompt(now);
        state.heard.note(now);
        state.unanswered = None;
        drop(state);
        if answered {
            self.answered.notify_one();
        }
    }

    /// A frame is about to be written.
    pub(super) fn note_written(&self) {
        let now = Instant::now();
        locked(&self.state).unanswered.get_or_insert(now);
    }

    /// Whether a frame was written so long ago, with nothing heard since, that
    /// it must not arrive any more.
    pub(super) fn overdue(&self) -> bool {
        let written = locked(&self.state).unanswered;
        written.is_some_and(|at| at.elapsed() >= WIFI_LOST_AFTER)
    }

    /// How long the drone has said nothing here.
    fn silence(&self) -> Duration {
        let now = Instant::now().into_std();
        locked(&self.state).heard.silence(now).unwrap_or_default()
    }

    /// When frames may be written, and when the drone is due a ping: `Ok` with
    /// the second while they may be now, else `Err` with the time to look again.
    pub(super) fn writable(&self) -> Result<Instant, Instant> {
        let now = Instant::now();
        let state = locked(&self.state);
        let ask_at = |silent| now + WIFI_ASK_AFTER.saturating_sub(silent);
        match (state.hold_until, state.heard.silence(now.into_std())) {
            (Some(until), _) if until > now => Err(until),
            (_, Some(silent)) if silent < WIFI_ASK_AFTER => Ok(ask_at(silent)),
            _ => Err(now + WIFI_ASK_AFTER),
        }
    }

    /// How long ago the radio heard the drone.
    fn radio_silence(&self, dedupe: &Mutex<Dedupe>) -> Option<Duration> {
        locked(dedupe).radio_silence(self.slot, Instant::now().into_std())
    }

    /// Settle which link carries this drone's commands now. `wanted` is the
    /// link the fleet table gives it. The commands a lost Wi-Fi link had not
    /// sent yet are appended to `radio`.
    pub(super) fn settle(
        &self,
        dedupe: &Mutex<Dedupe>,
        wanted: Option<Carrier>,
        radio: &mut Vec<u8>,
    ) -> Carrier {
        let on_radio = self
            .radio_silence(dedupe)
            .is_some_and(|silent| silent < RADIO_HEARD_FOR);
        let (now, connected) = (Instant::now(), self.connected());
        let mut state = locked(&self.state);
        let mut seen = Sight::of(&state.heard, on_radio, now.into_std());
        seen.wifi &= connected;
        let moved = state.choice.decide(now.into_std(), seen, wanted);
        let carrier = state.choice.carrier();
        if moved == Some(Why::WifiBack) {
            state.hold_until = Some(now + OVERTAKE_GUARD);
        }
        drop(state);
        if let Some(why) = moved {
            tracing::info!(slot = self.slot, ?carrier, ?why, "fleet_lan_commands_moved");
        }
        if carrier == Carrier::Rtl && moved.is_some() {
            self.queue.hand_over(self.slot, radio);
        }
        if connected && moved == Some(Why::WifiLost) {
            self.lost.notify_one();
        }
        carrier
    }

    pub(super) fn status(&self, dedupe: &Mutex<Dedupe>) -> Value {
        let ms = |d: Duration| d.as_millis() as u64;
        let now = Instant::now().into_std();
        let radio_silent = self.radio_silence(dedupe).map(ms);
        let id = locked(dedupe).ids.of(self.slot, now);
        let connected = self.connected();
        let state = locked(&self.state);
        let (heard, carrier) = (state.heard, state.choice.carrier());
        drop(state);
        let clean = heard.clean(now);
        json!({
            "slot": self.slot,
            "connected": connected,
            // The link its commands take: `wifi`, `rtl`, or `none` until it is
            // heard on either.
            "carrier": carrier,
            "wifi_silent_ms": heard.silence(now).map(ms),
            "wifi_clean_ms": if connected { ms(clean) } else { 0 },
            "radio_silent_ms": radio_silent,
            "system_id": id.map(|(id, _)| id),
            "system_id_age_ms": id.map(|(_, age)| ms(age)),
            "frames_in": self.frames_in.load(Ordering::Relaxed),
            "duplicates": self.duplicates.load(Ordering::Relaxed),
            "frames_out": self.queue.sent(),
            "repeated_shed": self.queue.shed(),
            "commands_lost": self.queue.commands_lost(),
            "commands_unconfirmed": self.queue.commands_unconfirmed(),
        })
    }

    /// Publish one message from the drone, a frame at a time.
    fn receive(&self, ground: &Ground, message: &Bytes) {
        for frame in Frames::new(message) {
            self.frames_in.fetch_add(1, Ordering::Relaxed);
            let now = Instant::now().into_std();
            if locked(&ground.dedupe).is_duplicate(self.slot, Bearer::Wifi, frame, now) {
                self.duplicates.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            frame_ingest::publish(
                &ground.fc,
                &ground.counters,
                &ground.relayed,
                self.slot,
                message.slice_ref(frame),
            );
        }
    }
}

/// Keep `link` up until the task is aborted.
pub(super) async fn run(link: std::sync::Arc<Link>, ground: std::sync::Arc<Ground>) {
    let station = Station::default();
    let drone = Peer::new(link.endpoint.mavlink, &link.endpoint.api_key);
    // One line per outage, not one per attempt.
    let mut reported = false;
    loop {
        let mut lasted = false;
        let end = match dial(&station, &drone).await {
            Ok(ws) => {
                reported = false;
                tracing::info!(slot = link.slot, "fleet_lan_link_up");
                // A loss of the connection before this one is not one of this.
                let _ = link.lost.notified().now_or_never();
                link.note_heard();
                link.connected.store(true, Ordering::Relaxed);
                let since = Instant::now();
                let end = pump(&link, &ground, ws).await;
                lasted = since.elapsed() > RETRY_INTERVAL;
                link.connected.store(false, Ordering::Relaxed);
                link.queue.closed(link.slot, link.silence());
                end
            }
            Err(e) => e,
        };
        if !reported {
            reported = true;
            tracing::warn!(slot = link.slot, reason = end, "fleet_lan_link_down");
        }
        if !lasted {
            tokio::time::sleep(RETRY_INTERVAL).await;
        }
    }
}

/// Open the drone's MAVLink WebSocket, on which each side has proven that it
/// holds the drone's key and signs what it sends.
async fn dial(station: &Station, drone: &Peer) -> Result<Socket, &'static str> {
    let dial = Dial {
        path: "/",
        max_message: MAX_MESSAGE,
        read_buffer: READ_BUFFER,
        prepare: set_socket,
        timeout: DIAL_TIMEOUT,
    };
    station.dial(drone, dial).await.map_err(|e| match e {
        LinkError::Stranger(_) => "not_the_drone",
        LinkError::Refused => "ticket_refused",
        LinkError::Unsigned => "unsigned_stream",
        LinkError::Timeout => "dial_timeout",
        LinkError::Unreachable(_) | LinkError::Body(_) => "dial_failed",
    })
}

/// Frames go out at once, and a connection that ends takes its unsent bytes with
/// it, so a command written just before a drone went out of range is not
/// delivered when it comes back.
fn set_socket(tcp: &TcpStream) -> std::io::Result<()> {
    tcp.set_nodelay(true)?;
    let sock = socket2::SockRef::from(tcp);
    sock.set_linger(Some(Duration::ZERO))?;
    #[cfg(target_os = "linux")]
    sock.set_tcp_user_timeout(Some(ACK_DEADLINE))?;
    Ok(())
}

/// Carry frames both ways until the link ends; returns why. The two directions
/// are polled side by side, so a write the drone does not take never holds up
/// what it sends.
async fn pump(link: &Link, ground: &Ground, ws: Socket) -> &'static str {
    let (mut write, mut read) = ws.split();
    let inbound = async {
        loop {
            let message = timeout(SILENCE_LIMIT, read.next()).await;
            if matches!(message, Ok(Some(Ok(_)))) {
                link.note_heard();
            }
            match message {
                Ok(Some(Ok(Message::Binary(message)))) => link.receive(ground, &message),
                Ok(Some(Ok(Message::Close(_))) | None) => break "closed",
                Ok(Some(Err(_))) => break "read_failed",
                Ok(Some(Ok(_))) => {}
                Err(_) => break "silent",
            }
        }
    };
    let outbound = async {
        loop {
            let message = match link.writable() {
                Ok(ask_at) => tokio::select! {
                    frames = link.queue.next() => {
                        link.note_written();
                        Message::Binary(frames.into())
                    }
                    () = tokio::time::sleep_until(ask_at) => match link.writable() {
                        // It spoke meanwhile.
                        Ok(_) => continue,
                        Err(_) => Message::Ping(Bytes::new()),
                    },
                },
                Err(again) => tokio::select! {
                    () = link.answered.notified() => continue,
                    () = tokio::time::sleep_until(again) => Message::Ping(Bytes::new()),
                },
            };
            if !matches!(timeout(SEND_TIMEOUT, write.send(message)).await, Ok(Ok(()))) {
                break "write_failed";
            }
        }
    };
    let overdue = async {
        let mut check = tokio::time::interval(CHECK);
        loop {
            check.tick().await;
            if link.overdue() {
                break "unanswered";
            }
        }
    };
    tokio::select! {
        end = inbound => end,
        end = outbound => end,
        end = overdue => end,
        () = link.lost.notified() => "lost",
    }
}
