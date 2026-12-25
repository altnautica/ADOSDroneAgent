//! The FC send paths and the three periodic send cadences.
//!
//! Splits the writer-side of [`FcConnection`] out of the connect/read FSM: the
//! raw byte/message send primitives, the 1 Hz companion heartbeat, the adaptive
//! paced stream-rate requests, and the rate-limited parameter sweep. Each is a
//! method on `FcConnection` using its interior mutability, so the run loop and
//! the periodic sender tasks share one connection.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

// `REQUEST_DATA_STREAM_DATA` is marked superseded by MAV_CMD_SET_MESSAGE_INTERVAL
// in the dialect, and it is deliberately retained here: firmware older than
// ArduPilot 4.1 honors no other stream-rate mechanism.
#[allow(deprecated)]
use ados_protocol::mavlink::ardupilotmega::{
    MavAutopilot, MavCmd, MavMessage, MavModeFlag, MavState, MavType, COMMAND_LONG_DATA,
    HEARTBEAT_DATA, PARAM_REQUEST_LIST_DATA, REQUEST_DATA_STREAM_DATA,
};
use ados_protocol::mavlink::{self, MavHeader};

use tokio::io::AsyncWriteExt;

use super::{FcConnection, LinkIo};

/// How often an unidentified ArduPilot is asked for its firmware banner.
const BANNER_RETRY: Duration = Duration::from_secs(3);

/// Parameter sweep timing.
const PARAM_RATE_LIMIT: Duration = Duration::from_secs(10);
const PARAM_DEADLINE: Duration = Duration::from_secs(30);

/// Where a client's bytes came from, as far as the socket that accepted them
/// could tell.
///
/// On a raw MAVLink socket only two answers are possible, because there is no
/// header to carry a credential and no handshake to hang one on: either the
/// peer address cleared the posture check, or it did not. The on-box IPC socket
/// can say one thing more, because a writer there can tell the socket it is
/// forwarding rather than producing. This is not a permission — it is
/// provenance, recorded so the one path that amplifies a client's reach can say
/// what it is amplifying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientOrigin {
    /// The peer cleared the posture check, or arrived on a trusted local
    /// transport (an on-box IPC socket, which is not reachable off the node)
    /// having claimed nothing to the contrary.
    Trusted,
    /// An on-box writer that has declared it is forwarding bytes which reached
    /// this node from elsewhere. Locally delivered, but not locally produced:
    /// the reach behind these bytes is whatever guards the hop they arrived on,
    /// which is not the on-box socket's own unreachability.
    Relayed,
    /// The peer did not clear the posture check. Admitted today, because these
    /// ports are advertised for third-party ground stations, but recorded.
    Unauthenticated,
}

impl ClientOrigin {
    /// Classify a payload the on-box IPC socket accepted.
    ///
    /// The socket is not reachable off the node, so a writer that says nothing
    /// is on-box in the sense that matters. A writer that has declared itself a
    /// forwarder is not, and the difference is the whole reason the identity is
    /// carried: the previous reading was a hardcoded [`Self::Trusted`] applied
    /// to every writer alike, which recorded traffic that had crossed a broker
    /// as if it had been produced on the node.
    pub fn from_ipc_peer(peer: &ados_protocol::ipc::IpcPeer) -> Self {
        if peer.off_box_source {
            Self::Relayed
        } else {
            Self::Trusted
        }
    }
}

/// Wall bound applied to every write to the flight controller.
///
/// No write may hold the writer mutex indefinitely. The mutex is the one choke
/// point every FC-bound byte passes through, including the unconditional 1 Hz
/// companion heartbeat, so a single unbounded write starves that heartbeat for
/// as long as the kernel takes to drain it — at 57600 baud a 64 KB blob from an
/// IPC client is roughly eleven seconds, long enough for the autopilot to trip
/// its own GCS failsafe while every surface on this node still reads connected.
const FC_WRITE_BUDGET: Duration = Duration::from_millis(500);

/// Largest single write admitted to the flight-controller writer.
///
/// A MAVLink v2 frame is at most 280 bytes and the batching producers cap a
/// concatenation at [`ados_protocol::aux_mux::AUX_MAX_PAYLOAD`] (1200), while
/// the IPC MAVLink socket will hand over anything up to the 64 KB frame cap.
/// Refusing an oversized blob BEFORE the lock is taken is strictly better than
/// starting it and hitting [`FC_WRITE_BUDGET`] partway, which costs a link
/// reconnect for one malformed client write. 4 KiB is comfortably above every
/// legitimate producer and is ~0.7 s of wire time on the slowest supported
/// link.
pub(crate) const FC_MAX_SINGLE_WRITE: usize = 4096;

/// How long the flight-controller TX byte counter may stay flat, on a link with
/// a writer installed, before the writer is declared dead.
///
/// This is the delta-counter half of the liveness judgement, and it exists
/// because "the writer mutex is held" and "the future has not returned" are
/// necessary but never sufficient evidence that bytes are moving. The demand
/// side needs no guessing: the 1 Hz companion heartbeat is unconditional
/// whenever a writer exists, so a healthy link advances this counter at least
/// once per second. Four seconds is four consecutive missed heartbeats — a
/// margin no scheduling jitter explains — and is shorter than the autopilot's
/// own GCS-failsafe windows, so the link is rebuilt before the vehicle reacts.
const FC_TX_STALL: Duration = Duration::from_secs(4);

/// The writer-liveness reference sample: the TX byte count last observed and
/// when it last actually moved.
#[derive(Debug)]
pub(super) struct TxLiveness {
    last_bytes: u64,
    last_progress_at: Instant,
}

impl TxLiveness {
    pub(super) fn new() -> Self {
        Self {
            last_bytes: 0,
            last_progress_at: Instant::now(),
        }
    }

    /// Re-arm the reference so the next window is judged from `at` onward. Used
    /// when a fresh writer is installed or when nothing is expected to move.
    fn rearm(&mut self, bytes: u64, at: Instant) {
        self.last_bytes = bytes;
        self.last_progress_at = at;
    }
}

/// Whether the writer must be torn down: `bytes` has not advanced for at least
/// `stall` since it last did. Advancing the counter re-arms the window.
///
/// Pure so the window itself is testable without a serial port.
fn tx_is_stalled(bytes: u64, state: &mut TxLiveness, at: Instant, stall: Duration) -> bool {
    if bytes != state.last_bytes {
        state.rearm(bytes, at);
        return false;
    }
    at.saturating_duration_since(state.last_progress_at) >= stall
}

impl LinkIo {
    /// Write `data` under the writer lock, bounded by `budget` inside it (see
    /// [`FcConnection::send_bytes_bounded`]). A failed or timed-out write
    /// drops the writer and asks for a reconnect of the link it failed on.
    /// `msp`: the flight controller speaks MSP, so MAVLink frames are taken out
    /// first, and `false` means nothing was left to write. Otherwise the
    /// unsigned frames are signed when `signing` is given: here, so that the
    /// order of the timestamps is the order on the wire.
    ///
    /// The write ends when the kernel has the bytes. It is not flushed: on a
    /// serial port a flush is a blocking `tcdrain` that no timeout can
    /// interrupt, so a port that stopped draining would hold this lock and a
    /// runtime worker for good. A full kernel buffer leaves the write pending
    /// instead, which `budget` bounds.
    async fn write_bounded(
        &self,
        data: &[u8],
        budget: Duration,
        msp: bool,
        signing: Option<&crate::signing::AgentSigning>,
    ) -> bool {
        let mut guard = self.writer.lock().await;
        let Some(w) = guard.as_mut() else {
            return false;
        };
        let admitted;
        let signed;
        let data = if msp {
            admitted = super::locked(&self.msp_gate).admit(data);
            if admitted.is_empty() {
                return false;
            }
            admitted.as_slice()
        } else if let Some(signing) = signing {
            signed = signing.sign(data);
            signed.as_ref()
        } else {
            data
        };
        match tokio::time::timeout(budget, w.write_all(data)).await {
            Ok(Ok(())) => {
                // The delta the TX watchdog reads. Bumped only on a completed
                // write, so the counter means bytes handed to the transport
                // rather than bytes a caller offered.
                self.tx_bytes
                    .fetch_add(data.len() as u64, Ordering::Relaxed);
                true
            }
            Ok(Err(e)) => {
                // The generation is read under the writer lock, so it names
                // the link this write actually failed on.
                let failed_gen = self.link_gen();
                *guard = None;
                drop(guard);
                tracing::warn!(error = %e, "fc_write_failed");
                self.request_reconnect(failed_gen);
                false
            }
            Err(_) => {
                // The stream may carry a partial frame. Re-open rather than
                // write the next frame onto it.
                let failed_gen = self.link_gen();
                *guard = None;
                drop(guard);
                tracing::warn!(
                    budget_ms = budget.as_millis() as u64,
                    "fc_write_timed_out_reconnecting"
                );
                self.request_reconnect(failed_gen);
                false
            }
        }
    }

    /// One watchdog tick (see [`FcConnection::tick_tx_watchdog`]). The
    /// writer, the byte count and the reference sample are read together
    /// under the writer lock, so a write that finished while the tick waited
    /// for the lock counts.
    async fn tick_watchdog(&self, transport_open: bool) {
        let mut writer = self.writer.lock().await;
        let now = Instant::now();
        let bytes = self.tx_bytes.load(Ordering::Relaxed);
        let mut sample = super::locked(&self.tx_liveness);

        // Nothing is expected to move with no writer installed: the link is
        // down, or this is the deliberately command-down-gated MAVLink-over-ELRS
        // lane, which installs no writer by design. Re-arm so a writer that
        // appears later is judged over a full window rather than inheriting a
        // stale one.
        if !transport_open || writer.is_none() {
            sample.rearm(bytes, now);
            return;
        }
        if !tx_is_stalled(bytes, &mut sample, now, FC_TX_STALL) {
            return;
        }
        *writer = None;
        let failed_gen = self.link_gen();
        // Re-arm so the replacement writer gets its own full window instead of
        // being torn down again on the next tick.
        sample.rearm(bytes, now);
        drop(sample);
        drop(writer);
        tracing::warn!(
            stall_ms = FC_TX_STALL.as_millis() as u64,
            tx_bytes = bytes,
            "fc_tx_stalled_reconnecting"
        );
        self.request_reconnect(failed_gen);
    }
}

impl FcConnection {
    pub(super) fn next_seq(&self) -> u8 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    fn our_header(&self) -> MavHeader {
        MavHeader {
            system_id: self.cfg.system_id,
            component_id: self.cfg.component_id,
            sequence: self.next_seq(),
        }
    }

    /// Write raw bytes to the FC, never signed. No-op when disconnected.
    /// Returns whether the frame was written in full.
    ///
    /// Bounded by [`FC_WRITE_BUDGET`], so no caller can hold the writer mutex —
    /// and therefore block the companion heartbeat — for an unbounded time.
    /// There is deliberately no unbounded write path left on this type.
    pub async fn send_bytes(&self, data: &[u8]) -> bool {
        self.send_bytes_bounded(data, FC_WRITE_BUDGET, false).await
    }

    /// Write raw bytes with a wall bound, treating a timeout as a broken link.
    ///
    /// The bound is applied here, inside the writer lock, rather than by
    /// wrapping this call in `tokio::time::timeout`. Cancelling the write future
    /// mid-flight is not free: the write may already have put an
    /// arbitrary prefix of the frame on the wire, and dropping it releases the
    /// lock with the stream in an unknown state. The next frame is then written
    /// straight onto that prefix, and the flight controller sees a corrupt frame
    /// it reports as a CRC failure — indistinguishable from line noise, and
    /// attributed to the radio rather than to us.
    ///
    /// So a timeout drops the writer and asks for a reconnect, exactly as a
    /// write error already does. Losing one frame and re-opening the link is the
    /// honest outcome; silently corrupting the following frame is not.
    ///
    /// `node`: this node's own services produced the bytes, so its unsigned
    /// frames are signed when the agent holds a key ([`crate::signing`]).
    ///
    /// Returns whether the frame was written in full.
    pub async fn send_bytes_bounded(&self, data: &[u8], budget: Duration, node: bool) -> bool {
        // Refused before the lock is taken: an oversized blob must not get the
        // chance to occupy the writer at all, and abandoning it partway would
        // force a reconnect for what is one bad client write.
        if data.len() > FC_MAX_SINGLE_WRITE {
            tracing::warn!(
                len = data.len(),
                cap = FC_MAX_SINGLE_WRITE,
                "fc_write_refused_oversize"
            );
            return false;
        }
        let signing = node.then(|| self.agent_signing());
        self.io
            .write_bounded(data, budget, self.speaks_msp(), signing)
            .await
    }

    /// Monotonic count of bytes this process has successfully written to the
    /// flight controller since start. The quantity the TX watchdog takes deltas
    /// of; also the honest answer to "is the host->FC direction moving".
    pub fn tx_bytes(&self) -> u64 {
        self.io.tx_bytes.load(Ordering::Relaxed)
    }

    /// One tick of the FC writer's TX-liveness watchdog. Call at ~1 Hz.
    ///
    /// A writer that exists and whose future has not returned is NOT evidence
    /// that bytes are reaching the flight controller: a wedged USB CDC-ACM node
    /// accepts writes into a driver buffer that never drains, and a caller
    /// blocked forever on the writer mutex leaves every send path silently
    /// stalled while the transport still reads open. This asserts the delta
    /// instead — [`Self::tx_bytes`] must advance, which the unconditional 1 Hz
    /// companion heartbeat guarantees on any live link — and tears the writer
    /// down when it does not, so the run loop rebuilds the link.
    ///
    /// A flight controller that speaks MSP gets no heartbeat, so a flat counter
    /// says nothing there and the watchdog stands down.
    pub async fn tick_tx_watchdog(&self) {
        self.io.tick_watchdog(self.takes_requests()).await;
    }

    /// Whether this router may send the flight controller messages of its own:
    /// the transport is open and the other end does not speak MSP.
    pub(super) fn takes_requests(&self) -> bool {
        self.transport_open() && !self.speaks_msp()
    }

    /// Serialise `msg` with this node's identity and write it to the FC,
    /// signed with link id 2 when the agent holds a signing key.
    /// Returns whether it reached the flight controller: `false` for a frame
    /// that could not be serialised, a flight controller that speaks MSP, no
    /// installed writer, or a failed write. A `COMMAND_LONG` that was written is
    /// watched for its ACK ([`own_acks`]).
    pub(super) async fn send_msg(&self, msg: &MavMessage) -> bool {
        if self.speaks_msp() {
            return false;
        }
        let Ok(bytes) = mavlink::serialize_v2(self.our_header(), msg) else {
            return false;
        };
        let command = match msg {
            MavMessage::COMMAND_LONG(c) => Some(c.command as u16),
            _ => None,
        };
        if let Some(command) = command {
            self.sched.own_acks.sent(command, self.clock.now());
        }
        let written = self.send_bytes_bounded(&bytes, FC_WRITE_BUDGET, true).await;
        if let Some(command) = command.filter(|_| !written) {
            self.sched.own_acks.unsent(command);
        }
        written
    }

    /// This router's own commands the flight controller never acknowledged.
    pub fn command_acks_missing(&self) -> u64 {
        self.sched.own_acks.missing()
    }

    /// [`Self::send_msg`] for this crate's own background tasks (the mission
    /// mirror's download) and the in-process simulation that drives them.
    pub async fn send_own(&self, msg: &MavMessage) -> bool {
        self.send_msg(msg).await
    }

    /// This router's own `(system id, component id)`.
    pub fn our_ids(&self) -> (u8, u8) {
        (self.cfg.system_id, self.cfg.component_id)
    }

    /// Send the 1 Hz companion heartbeat so the FC registers a valid GCS-class
    /// component and does not trip its GCS failsafe.
    pub async fn send_heartbeat(&self) {
        let msg = MavMessage::HEARTBEAT(HEARTBEAT_DATA {
            custom_mode: 0,
            mavtype: MavType::MAV_TYPE_ONBOARD_CONTROLLER,
            autopilot: MavAutopilot::MAV_AUTOPILOT_INVALID,
            base_mode: MavModeFlag::empty(),
            system_status: MavState::MAV_STATE_UNINIT,
            mavlink_version: 3,
        });
        self.send_msg(&msg).await;
    }

    /// `MAV_CMD_DO_SET_MODE` to ArduPilot custom mode `mode`, as the router.
    /// Returns whether it was written to the flight controller.
    pub async fn send_set_mode(&self, mode: u32) -> bool {
        let cmd = MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            target_system: self.target_system.load(Ordering::Relaxed),
            target_component: self.target_component.load(Ordering::Relaxed),
            command: MavCmd::MAV_CMD_DO_SET_MODE,
            confirmation: 0,
            param1: MavModeFlag::MAV_MODE_FLAG_CUSTOM_MODE_ENABLED.bits() as f32,
            param2: mode as f32,
            param3: 0.0,
            param4: 0.0,
            param5: 0.0,
            param6: 0.0,
            param7: 0.0,
        });
        self.send_msg(&cmd).await
    }

    /// What the flight controller's last HEARTBEAT said, for the pilot-death
    /// failsafe. `None` until one arrived.
    pub async fn heartbeat_view(&self) -> Option<crate::pilot_link::HeartbeatView> {
        crate::pilot_link::HeartbeatView::of(&*self.state.lock().await)
    }
}

mod client;
mod landed_request;
use landed_request::LandedStateRequest;
mod own_acks;
mod rates;
use rates::stream_rates;
mod sensor_sends;
mod streams;
mod ticks;
pub(crate) use ticks::Scheduler;
mod stream_watch;
pub(super) use stream_watch::StreamWatch;

#[cfg(test)]
mod identity_tests;
#[cfg(test)]
mod msp_tests;
#[cfg(test)]
mod signing_tests;
#[cfg(test)]
mod stream_rate_tests;
#[cfg(test)]
mod tests;
