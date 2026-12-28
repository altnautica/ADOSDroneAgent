//! The hotspot leg to one drone's pilot: its own `WS /api/v1/pilot/stream`,
//! on which each side proves that it holds the drone's pairing key.
//!
//! The leg is open while somebody wants the drone and for [`IDLE`] after. The
//! drone sends its state ten times a second, and a leg that says nothing for
//! [`WIFI_ASK_AFTER`] is pinged, so silence means the link is gone whatever the
//! socket says. Which link carries the drone's frames is [`LinkChoice`]'s rule,
//! asked through [`Leg::settle`].
//!
//! An old stick position must never reach a drone late. So only the newest
//! stick frame of a surface waits, and not for long; nothing is written to a
//! drone that has not answered for [`WIFI_ASK_AFTER`]; a write the socket does
//! not take within `WRITE_DEADLINE` ends the connection, bytes the drone does
//! not acknowledge end it too (Linux), and the socket is closed by a reset,
//! which throws away what the kernel still held. The connection ending is not a
//! request: the drone's pilot knows a surface by the `sid` in its frames, so a
//! surface that goes on over the radio is the same one to it.
//!
//! Every surface's frames share the one socket. When the radio takes the drone
//! over, what the socket had not been given yet goes there, in order, and only
//! there. An action already written is answered with the drone's own
//! `action_result`, or with nobody knowing when the leg is lost first; it is not
//! sent again, since the drone may have it.
//!
//! [`WIFI_ASK_AFTER`]: ados_link_model::link_choice::WIFI_ASK_AFTER

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ados_link_model::fleet_members::Bearer;
use ados_link_model::link_choice::{Heard as LinkHeard, LinkChoice, Sight, Why};
use ados_protocol::pilot::{self, ActionResult};
use tokio::sync::{broadcast, oneshot, Notify};
use tokio::time::Instant;

use super::roster::Heard;
use crate::aux_consumer::AuxCounters;

mod connection;

use connection::Connection;

/// A stick frame that waited this long is not sent: the drone's pilot has
/// braked to a hold by then.
const STICK_MAX_AGE: Duration = Duration::from_millis(300);
/// How long a leg nobody wants stays open.
const IDLE: Duration = Duration::from_secs(10);
/// Frames waiting for the socket before new ones are refused.
const QUEUE_MAX: usize = 64;

/// What a waiting frame is, for the order rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// Sticks: only the newest one waits.
    Input,
    /// `release` or `bye`: no older stick frame may follow it.
    Stop,
    Other,
}

/// One frame for a drone's pilot.
#[derive(Debug, Clone, Copy)]
pub(super) struct Frame<'a> {
    pub(super) kind: Kind,
    /// The radio gets a copy of its own, so this one is not handed over to it.
    pub(super) both: bool,
    pub(super) sid: Option<&'a str>,
    /// The `pilot.v1` body as the surface sent it.
    pub(super) body: &'a [u8],
}

/// An action waiting for the drone's answer.
pub(super) struct Asked {
    pub(super) name: String,
    pub(super) id: Option<String>,
    pub(super) reply: oneshot::Sender<ActionResult>,
}

impl Asked {
    /// Nobody waits for the answer any more.
    pub(super) fn abandoned(&self) -> bool {
        self.reply.is_closed()
    }

    pub(super) fn answer(self, done: Result<(), String>) {
        let _ = self.reply.send(ActionResult {
            name: self.name,
            id: self.id,
            ok: done.is_ok(),
            err: done.err(),
        });
    }
}

struct Item {
    kind: Kind,
    both: bool,
    sid: Option<String>,
    body: Vec<u8>,
    asked: Option<Asked>,
    at: Instant,
}

/// A frame the leg had not sent when the radio took the drone over.
pub(super) struct HandedOver {
    pub(super) body: Vec<u8>,
    /// The action it is: refused when this is dropped unanswered.
    pub(super) asked: Option<Asked>,
}

#[derive(Default)]
struct State {
    /// The drone has spoken on the connection there is.
    open: bool,
    heard: LinkHeard,
    choice: LinkChoice,
    wanted: Option<Instant>,
    queue: VecDeque<Item>,
}

impl State {
    /// Whether frames can go out on this leg now.
    fn up(&self) -> bool {
        self.open && self.heard.up(Instant::now().into_std())
    }

    /// Whether the drone answers at once, so that nothing written now arrives
    /// late.
    fn prompt(&self) -> bool {
        self.open && self.heard.prompt(Instant::now().into_std())
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Notify,
    /// The radio took the drone over.
    lost: Notify,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wanted(&self) -> bool {
        self.state().wanted.is_some_and(|t| t.elapsed() < IDLE)
    }

    /// Something came from the drone on the open connection; whether it is the
    /// first.
    fn note_heard(&self) -> bool {
        let mut s = self.state();
        s.heard.note(Instant::now().into_std());
        !std::mem::replace(&mut s.open, true)
    }

    /// The next frame to write now. Sticks that waited too long are dropped.
    fn next(&self, counters: &AuxCounters) -> Option<Item> {
        let mut s = self.state();
        if !s.prompt() {
            return None;
        }
        while let Some(item) = s.queue.pop_front() {
            if item.kind != Kind::Input || item.at.elapsed() < STICK_MAX_AGE {
                return Some(item);
            }
            counters.note_pilot_frames_unsent(1);
        }
        None
    }

    /// The connection ended. What waits stays for the radio to take over. A leg
    /// nobody wants starts afresh the next time.
    fn close(&self, idle: bool) {
        let mut s = self.state();
        s.open = false;
        if idle {
            s.choice = LinkChoice::default();
        }
    }
}

/// Count frames no link took and say so.
fn count_lost(lost: &[Item], counters: &AuxCounters, slot: u8) {
    if lost.is_empty() {
        return;
    }
    counters.note_pilot_frames_unsent(lost.len() as u64);
    let stops = lost.iter().filter(|i| i.kind == Kind::Stop).count();
    tracing::warn!(slot, frames = lost.len(), stops, "pilot_leg_frames_lost");
}

/// One drone's hotspot leg. Dropping it closes the connection.
pub(super) struct Leg {
    slot: u8,
    shared: Arc<Shared>,
    counters: AuxCounters,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Leg {
    fn drop(&mut self) {
        self.task.abort();
        let waiting: Vec<Item> = self.shared.state().queue.drain(..).collect();
        count_lost(&waiting, &self.counters, self.slot);
    }
}

impl Leg {
    /// `states` gets every state the drone sends, tagged with `slot`.
    pub(super) fn spawn(
        slot: u8,
        at: SocketAddr,
        key: String,
        states: broadcast::Sender<Heard>,
        counters: AuxCounters,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let end = Connection {
            slot,
            at,
            key,
            states,
            counters: counters.clone(),
            shared: shared.clone(),
        };
        Self {
            slot,
            shared,
            counters,
            task: tokio::spawn(end.run()),
        }
    }

    /// Whether the drone is heard on this leg now.
    pub(super) fn live(&self) -> bool {
        self.shared.state().up()
    }

    /// Settle which link carries the drone's frames now: [`Bearer::None`] when
    /// neither does. `radio` says whether the drone is heard there, `table`
    /// which link the fleet table gives it. What the lost leg still held is
    /// appended to `held`, for the radio.
    pub(super) fn settle(
        &self,
        radio: bool,
        table: Option<Bearer>,
        held: &mut Vec<HandedOver>,
    ) -> Bearer {
        let now = Instant::now().into_std();
        let mut s = self.shared.state();
        let mut seen = Sight::of(&s.heard, radio, now);
        seen.wifi &= s.open;
        let by_radio = if radio { Bearer::Rtl } else { Bearer::None };
        // A leg that was never open is not lost: the radio serves until it is.
        if s.choice.carrier() == Bearer::None && !seen.wifi {
            return by_radio;
        }
        let mut moved = s.choice.decide(now, seen, table);
        if moved == Some(Why::Found) {
            moved = s.choice.decide(now, seen, table);
        }
        let carrier = s.choice.carrier();
        let mut lost = Vec::new();
        if carrier == Bearer::Rtl && moved.is_some() {
            for item in std::mem::take(&mut s.queue) {
                match item.kind {
                    Kind::Input => lost.push(item),
                    _ if item.both => {}
                    _ => held.push(HandedOver {
                        body: item.body,
                        asked: item.asked,
                    }),
                }
            }
        } else if !s.open && !radio {
            lost.extend(s.queue.drain(..));
        }
        let open = s.open;
        drop(s);
        if let Some(why) = moved {
            tracing::info!(slot = self.slot, ?carrier, ?why, "pilot_link_moved");
            if open && why == Why::WifiLost {
                self.shared.lost.notify_one();
            }
        }
        count_lost(&lost, &self.counters, self.slot);
        match carrier {
            Bearer::Wifi if seen.wifi => Bearer::Wifi,
            _ => by_radio,
        }
    }

    /// Somebody wants the drone: open the leg, or keep it open.
    pub(super) fn want(&self) {
        let was = self.shared.state().wanted.replace(Instant::now());
        if was.is_none_or(|t| t.elapsed() >= IDLE) {
            self.shared.wake.notify_one();
        }
    }

    /// Wait until the leg carries frames, or until `by`.
    pub(super) async fn opened(&self, by: Instant) {
        while !self.live() && Instant::now() < by {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Send one frame that needs no answer. `false`: the leg does not take it.
    pub(super) fn send(&self, frame: Frame<'_>) -> bool {
        self.push(frame, None)
    }

    /// Send an action. The receiver yields the drone's own answer, and fails
    /// when the leg is lost before it came.
    pub(super) fn ask(
        &self,
        action: &pilot::ActionReq,
        frame: Frame<'_>,
    ) -> Option<oneshot::Receiver<ActionResult>> {
        let (reply, answer) = oneshot::channel();
        let asked = Asked {
            name: action.name.clone(),
            id: action.id.clone(),
            reply,
        };
        self.push(frame, Some(asked)).then_some(answer)
    }

    fn push(&self, frame: Frame<'_>, asked: Option<Asked>) -> bool {
        {
            let mut s = self.shared.state();
            if !s.up() {
                return false;
            }
            if frame.kind != Kind::Other {
                s.queue
                    .retain(|i| i.kind != Kind::Input || i.sid.as_deref() != frame.sid);
            }
            if s.queue.len() >= QUEUE_MAX {
                return false;
            }
            s.queue.push_back(Item {
                kind: frame.kind,
                both: frame.both,
                sid: frame.sid.map(str::to_owned),
                body: frame.body.to_vec(),
                asked,
                at: Instant::now(),
            });
        }
        self.shared.wake.notify_one();
        true
    }
}

#[cfg(test)]
mod tests;
