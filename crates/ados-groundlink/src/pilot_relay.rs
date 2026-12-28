//! The drone pilot's socket on a ground station.
//!
//! A ground station runs no pilot of its own. This serves `pilot.sock` with the
//! same `pilot.v1` framing so the ground station's native controller service,
//! its cockpit and the control front's pilot stream talk to it exactly as they
//! would to a drone's pilot:
//!
//! - `input`, `release`, `session.take`, `hb`, `bye` and `action` go to one
//!   drone: the one whose device id the frame names in `target_device`, or, for a
//!   connection that names none, the one that was the only registered one when it
//!   first sent something ([`roster::Unnamed`]). With no such drone the frame is
//!   not sent: an action is answered `ok: false` with the reason, any other frame
//!   is counted and logged at a limited rate.
//! - A frame takes one link: the hotspot leg ([`leg`]) or the radio's aux
//!   uplink, addressed to the drone ([`aux_mux::DroneAddress`]), one datagram each
//!   and never batched. Every drone on the channel hears it and that one takes
//!   it; its pilot reads the device id in the frame as well. Which link it is is
//!   [`ados_link_model::link_choice`]'s rule: the radio after half a second of
//!   silence on the leg, decided here on what this relay hears, and back once the
//!   `fleet-members` table says so. While that table is missing the drone stays on
//!   the link that works. Each body goes out as the surface sent it, so its `sid`
//!   (the surface instance id) reaches the drone's pilot on either link and the
//!   surface stays one surface when the link changes.
//! - `hb` and `bye` go over both links while both reach the drone. An `hb` says
//!   only that the surface is still there, so a second one is harmless and one
//!   link dropping starts no lost-link action. `bye` follows it on each link,
//!   so that no older `hb` has the last word.
//! - An action is answered with the drone's own verdict: over the hotspot with
//!   its `action_result`, over the radio with what its state says of the action's
//!   id ([`answers`]). Without either the answer is that nobody knows.
//! - A drone that neither link hears still gets everything but sticks over the
//!   radio: its downlink may be weaker than its uplink, and a Return must not wait
//!   for it. A drone whose software does not know addressed frames gets nothing
//!   over the radio, and its operator is told to update it.
//! - A `subscribe` client receives the `state` of the drone it named, or of the
//!   one its connection is for when it named none; it changes drone by subscribing
//!   again. States already queued for it are the earlier drone's, so a surface
//!   that must not mix two opens a new connection. The socket's slow-client
//!   policy is `drop_frame`: a subscriber whose queue is full misses that
//!   state, counted in the aux lane counters.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use ados_link_model::pilot_target;
use ados_protocol::aux_egress::AuxEgress;
use ados_protocol::aux_mux::{self, AuxChannel, DroneAddress};
use ados_protocol::ipc::bind_command_socket;
use ados_protocol::ipc::supervise::serve_supervised;
use ados_protocol::pilot::{self, ActionResult};
use ados_protocol::radio_groups::Addressee;
use ados_protocol::shutdown::Shutdown;
use bytes::Bytes;
use tokio::sync::{broadcast, oneshot};
use tokio::time::Instant;

use crate::aux_consumer::{AuxCounters, PilotStateSink};
use crate::aux_peers::AuxPeerCache;
use crate::fleet::{FleetRegistry, FLEET_RECONCILE_INTERVAL};

mod answers;
mod client;
mod leg;
mod roster;

use answers::Answers;
use client::{client, Action};
use leg::{Asked, Frame, HandedOver, Kind};
use roster::{Heard, Link, Refusal, Roster, Route};

/// The socket path (the run dir, honouring `ADOS_RUN_DIR`).
pub fn socket_path() -> PathBuf {
    PathBuf::from(crate::paths::run_path(ados_protocol::paths::PILOT_SOCK))
}

/// States held for a subscriber task that has not run yet: a second of three
/// drones on the hotspot at 10 Hz each.
const STATE_QUEUE: usize = 32;
/// How often the fleet table is read for the drones' links.
const MEMBERS_INTERVAL: Duration = Duration::from_secs(1);
/// How often every drone's link is settled, so that one nothing is sent to
/// changes link too. A frame settles its own drone's link first.
const SETTLE_INTERVAL: Duration = Duration::from_millis(100);
/// How long an action waits for the hotspot leg to open.
const OPEN_WAIT: Duration = Duration::from_secs(2);
/// Unsent frames are logged at most this often: sticks come at 50 Hz.
const UNSENT_LOG_INTERVAL: Duration = Duration::from_secs(5);

pub struct PilotRelay {
    egress: Option<AuxEgress>,
    roster: Roster,
    state: broadcast::Sender<Heard>,
    answers: Answers,
    counters: AuxCounters,
    unsent_logged: Mutex<Option<Instant>>,
}

impl PilotRelay {
    /// `peers` says which slots the receive chain hears.
    pub fn new(egress: AuxEgress, peers: AuxPeerCache, counters: AuxCounters) -> Arc<Self> {
        let (state, _) = broadcast::channel(STATE_QUEUE);
        let roster = Roster::new(peers, state.clone(), counters.clone());
        Arc::new(Self::with_roster(Some(egress), roster, state, counters))
    }

    fn with_roster(
        egress: Option<AuxEgress>,
        roster: Roster,
        state: broadcast::Sender<Heard>,
        counters: AuxCounters,
    ) -> Self {
        Self {
            egress,
            roster,
            state,
            answers: Answers::default(),
            counters,
            unsent_logged: Mutex::new(None),
        }
    }

    /// The drone a frame is for; asking for it opens its hotspot leg. What its
    /// lost leg still held goes up the radio before the frame does.
    async fn route(&self, target: &str) -> Result<Route, Refusal> {
        let mut route = self.roster.route(target)?;
        if let Some(leg) = &route.leg {
            leg.want();
        }
        for frame in std::mem::take(&mut route.held) {
            self.hand_over(route.address, frame).await;
        }
        Ok(route)
    }

    /// Settle every drone's link, and answer the actions no drone answered.
    async fn settle(&self) {
        self.answers.expire();
        for (to, frame) in self.roster.settle() {
            self.hand_over(to, frame).await;
        }
    }

    /// Send up the radio what a lost hotspot leg had not sent.
    async fn hand_over(&self, to: DroneAddress, frame: HandedOver) {
        match self.radio(to, &frame.body).await {
            Ok(()) => {
                if let Some(asked) = frame.asked {
                    self.answers.wait(to.slot, asked, Instant::now());
                }
            }
            Err(why) => self.note_unsent("handed_over", None, why),
        }
    }

    /// Send one request body up the radio to the drone at `to`, on the radio
    /// group it is on.
    async fn radio(&self, to: DroneAddress, body: &[u8]) -> Result<(), Refusal> {
        if self.roster.outdated(to) {
            return Err(Refusal::Outdated);
        }
        let egress = self.egress.as_ref().ok_or(Refusal::RadioDown)?;
        let payload = aux_mux::to_drone(to, AuxChannel::Pilot, body);
        egress
            .send_to(Addressee::Slot(to.slot), AuxChannel::ToDrone, &payload)
            .await
            .map_err(|e| {
                tracing::debug!(error = %e, "pilot_relay_uplink_failed");
                Refusal::RadioDown
            })
    }

    /// Send a frame nobody waits on: sticks, a session op or a heartbeat. With
    /// `both` it goes over every link that reaches the drone.
    async fn send(
        &self,
        kind: Kind,
        both: bool,
        sid: Option<&str>,
        target: &str,
        body: &[u8],
    ) -> Result<(), Refusal> {
        let route = self.route(target).await?;
        // Sticks are of no use to a drone whose state nobody sees. The rest may
        // still arrive, and is for this drone alone.
        let blind = route.link.is_none() && kind != Kind::Input;
        let on = |link| match both {
            _ if link == Link::Radio && blind => true,
            true if link == Link::Radio => route.radio_heard,
            true => route.leg.as_ref().is_some_and(|l| l.live()),
            false => route.link == Some(link),
        };
        let mut sent = Err(Refusal::Unreachable);
        if on(Link::Hotspot) {
            let frame = Frame {
                kind,
                both,
                sid,
                body,
            };
            if route.leg.as_ref().is_some_and(|leg| leg.send(frame)) {
                sent = Ok(());
            }
        }
        if on(Link::Radio) {
            let by_radio = self.radio(route.address, body).await;
            sent = sent.or(by_radio);
        }
        sent
    }

    /// Send an action, and return where the drone's answer comes. One that neither
    /// link hears is sent it over the radio all the same.
    async fn act(&self, a: &Action) -> Result<oneshot::Receiver<ActionResult>, Refusal> {
        let mut route = self.route(&a.target).await?;
        // A one-shot request finds the leg closed: give it the time to open.
        if let (None, Some(leg)) = (route.link, route.leg.clone()) {
            leg.opened(a.at + OPEN_WAIT).await;
            route = self.route(&a.target).await?;
        }
        if let (Some(Link::Hotspot), Some(leg)) = (route.link, &route.leg) {
            let frame = Frame {
                kind: Kind::Other,
                both: false,
                sid: a.sid.as_deref(),
                body: &a.body,
            };
            return leg.ask(&a.req, frame).ok_or(Refusal::Unreachable);
        }
        // The answer may be there before the send returns.
        let (reply, answer) = oneshot::channel();
        let asked = Asked {
            name: a.req.name.clone(),
            id: a.req.id.clone(),
            reply,
        };
        self.answers.wait(route.address.slot, asked, a.at);
        match self.radio(route.address, &a.body).await {
            Err(Refusal::RadioDown) if route.link.is_none() => Err(Refusal::Unreachable),
            sent => sent.map(|()| answer),
        }
    }

    /// Count a frame that was not sent, and say so once in a while.
    fn note_unsent(&self, op: &str, target: Option<&str>, why: Refusal) {
        self.counters.note_pilot_frames_unsent(1);
        let mut logged = self
            .unsent_logged
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if logged.is_none_or(|t| t.elapsed() >= UNSENT_LOG_INTERVAL) {
            *logged = Some(Instant::now());
            tracing::warn!(
                op,
                target,
                why = why.as_str(),
                unsent = self.counters.snapshot().pilot_frames_unsent,
                "pilot_relay_frame_not_sent"
            );
        }
    }
}

impl PilotStateSink for PilotRelay {
    fn deliver(&self, slot: u8, payload: &[u8]) {
        // The first byte is the sender's system id, for a receiver that has no
        // slot to know it by.
        let Some((_, body)) = payload.split_first() else {
            return;
        };
        if let Some((_, state)) = pilot::peek_op(body).ok().filter(|(op, _)| op == "state") {
            self.answers.hear(slot, &state);
            let _ = self.state.send(Heard {
                slot,
                link: Link::Radio,
                body: Bytes::copy_from_slice(body),
            });
        }
    }
}

/// Follow the fleet until `shutdown` fires: the registry on the cadence every
/// consumer of it shares, the fleet table once a second, and the link of every
/// drone ten times a second.
pub async fn follow_fleet(relay: Arc<PilotRelay>, registry: &Path, shutdown: Shutdown) {
    let mut registry_tick = tokio::time::interval(FLEET_RECONCILE_INTERVAL);
    let mut members_tick = tokio::time::interval(MEMBERS_INTERVAL);
    let mut settle_tick = tokio::time::interval(SETTLE_INTERVAL);
    settle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            // The registry first: the table's rows are matched to its drones.
            biased;
            () = shutdown.wait() => return,
            _ = registry_tick.tick() => relay.roster.set_fleet(&FleetRegistry::load(registry)),
            _ = members_tick.tick() => {
                let run_dir = ados_protocol::paths::run_dir();
                let table = pilot_target::read_members(&run_dir, SystemTime::now());
                relay.roster.set_members(table.as_ref());
            }
            _ = settle_tick.tick() => relay.settle().await,
        }
    }
}

/// Serve the socket until `shutdown` fires. A failed bind is retried and a
/// broken listener is bound again ([`serve_supervised`]).
pub async fn serve(relay: Arc<PilotRelay>, path: &Path, shutdown: Shutdown) {
    serve_supervised(
        "pilot-relay",
        || bind_command_socket(path, 0o660),
        |stream| {
            tokio::spawn(client(Arc::clone(&relay), stream));
        },
        shutdown,
    )
    .await;
}

#[cfg(test)]
mod tests;
