//! Ground station's outbound half of the aux MAVLink pair: batch bytes a
//! connected GCS client sends and radiate them on the aux uplink (radio_id 3)
//! instead of writing to a local flight controller that does not exist.
//!
//! The mirror of [`crate::aux_tee`] (drone -> ground), but simpler: the
//! ground's `wfb_tx -p3` process is spawned unconditionally by
//! `ados-groundlink` the moment its receive chain comes up, so unlike the
//! drone's `radio-aux.sock` there is no open/close stream lifecycle to
//! negotiate here — the ingress is always live, so this is just frame, batch,
//! and send.
//!
//! ## Why a client's outbound bytes end up here at all
//!
//! A ground station relaying a linked drone has no flight controller of its
//! own, so [`crate::connection::FcConnection::send_bytes`] used to be a
//! silent no-op for anything a connected GCS sent: the request reached the
//! ground station and went no further. This sender is what
//! `FcConnection::send_bytes` falls back to when no local FC writer is
//! installed, closing the ground-to-drone half of the relay (the drone-to-GCS
//! half has run since the aux downlink lane was wired up).
//!
//! ## Batching
//!
//! Mirrors [`crate::aux_tee`]'s batching window: several small frames (a
//! retry batch of `PARAM_REQUEST_READ`s, say) collapse into one datagram
//! rather than one radio transmission per frame, because this lane's loss
//! tracks packets per second rather than bytes. A stick, mode or command
//! frame ([`URGENT_MESSAGES`]) does not wait: it sends the batch at once.
//!
//! ## Which drone hears it
//!
//! One uplink transmission reaches every drone on its radio channel, and a MAVLink
//! system id does not tell them apart: several may use the same one. A frame for
//! one drone therefore carries that drone's [`DroneAddress`], and the others drop
//! it. What is for everyone goes out without one. [`FleetLan::route`] says which
//! drone a frame is for, and takes the ones that leave over the hotspot out of the
//! stream after the standby gate, so that applies to either link.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ados_protocol::aux_mux::{self, AuxChannel, DroneAddress, AUX_MAX_PAYLOAD, TO_DRONE_LEN};
use ados_protocol::mavlink::{msg_id, Frames};
use ados_protocol::radio_groups::UplinkPorts;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::fleet_lan::FleetLan;
use lanes::Lanes;

/// How long a partial batch waits for more frames before it is flushed as its
/// own datagram. Matches `aux_tee::BATCH_WINDOW` — the same lane, the same
/// packet-rate constraint, in the opposite direction.
const BATCH_WINDOW: Duration = Duration::from_millis(50);

/// Messages that go on the air at once, with whatever the batch holds:
/// SET_MODE, MANUAL_CONTROL, RC_CHANNELS_OVERRIDE, COMMAND_INT, COMMAND_LONG.
const URGENT_MESSAGES: [u32; 5] = [11, 69, 70, 75, 76];

/// Whether `chunk` holds one of the [`URGENT_MESSAGES`].
fn urgent(chunk: &[u8]) -> bool {
    Frames::new(chunk).any(|f| msg_id(f).is_some_and(|id| URGENT_MESSAGES.contains(&id)))
}

/// Outbound queue depth. A client sending faster than the aux lane can carry
/// is a real backpressure condition on a lossy radio link, not a bug to size
/// away; bound it so a stalled uplink cannot grow this queue without limit.
const QUEUE_DEPTH: usize = 256;

/// A client's bytes and the drone it named, if it named one.
type Outgoing = (Option<DroneAddress>, Vec<u8>);

/// A handle to the batching task. Cheap to clone; every clone shares the same
/// outbound queue and background sender.
#[derive(Clone)]
pub struct AuxUplinkSender {
    tx: mpsc::Sender<Outgoing>,
    blocked_standby: Arc<AtomicU64>,
    queue_full_dropped: Arc<AtomicU64>,
    partial_dropped: Arc<AtomicU64>,
    lan: Arc<FleetLan>,
}

impl AuxUplinkSender {
    /// Queue `data` for the uplink, from a client that named the drone `to` or
    /// none. Returns whether it was queued.
    /// Best-effort: a full queue means the uplink is genuinely falling behind
    /// the client, and blocking the caller here would stall the connection
    /// handler that owns this byte stream, so an over-full queue drops the
    /// frame, counts it, and reports `false` rather than back pressuring the
    /// caller.
    pub fn send(&self, data: &[u8], to: Option<DroneAddress>) -> bool {
        if self.tx.try_send((to, data.to_vec())).is_err() {
            self.queue_full_dropped.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(len = data.len(), "aux_uplink_queue_full_dropped_frame");
            return false;
        }
        true
    }

    /// Frames refused because the system id they name is not the one drone's they
    /// can be for. Cumulative.
    pub fn blocked_sysid_conflict(&self) -> u64 {
        self.lan.refused()
    }

    /// Frames refused because this ground station stands by while a phone
    /// holds the fleet's uplink (reason `uplink_standby`). Cumulative.
    pub fn blocked_standby(&self) -> u64 {
        self.blocked_standby.load(Ordering::Relaxed)
    }

    /// The hotspot links this uplink routes to, for the state snapshot.
    pub fn lan(&self) -> &Arc<FleetLan> {
        &self.lan
    }

    /// Chunks dropped because the outbound queue was full. Cumulative.
    pub fn queue_full_dropped(&self) -> u64 {
        self.queue_full_dropped.load(Ordering::Relaxed)
    }

    /// Trailing partial frames dropped because they could not fit one aux
    /// datagram. Cumulative.
    pub fn partial_dropped(&self) -> u64 {
        self.partial_dropped.load(Ordering::Relaxed)
    }

    /// A sender whose queue nothing drains, for tests that need a full queue.
    #[cfg(test)]
    pub(crate) fn detached(depth: usize) -> (Self, mpsc::Receiver<Outgoing>) {
        let (tx, rx) = mpsc::channel(depth);
        let sender = Self {
            tx,
            blocked_standby: Arc::new(AtomicU64::new(0)),
            queue_full_dropped: Arc::new(AtomicU64::new(0)),
            partial_dropped: Arc::new(AtomicU64::new(0)),
            lan: FleetLan::one_for_test(),
        };
        (sender, rx)
    }
}

/// Spawn the batching task, targeting the ground station's own aux-uplink
/// loopback ingress on `target_port`, and with several radio groups each group's
/// own (paired with `ados-groundlink`'s
/// `AUX_TX_PORT`, currently 5602 on both sides of the aux pair by
/// convention — see that crate's `wfb_rx::args` for the receiving `wfb_tx`
/// this feeds). `ados-mavlink-router` does not depend on `ados-groundlink`,
/// so the port travels as a plain config value rather than a shared const,
/// and the uplink state is read from a sidecar under the run dir. `lan` holds the links of the drones on the hotspot.
pub fn spawn(target_port: u16, lan: Arc<FleetLan>) -> AuxUplinkSender {
    spawn_with(
        UplinkPorts::from_run_dir(
            &ados_protocol::paths::run_dir(),
            ados_protocol::radio_groups::BASE_CONTROL_PORT,
            target_port,
        ),
        lan,
        ados_protocol::paths::wfb_stats_json(),
    )
}

fn spawn_with(ports: UplinkPorts, lan: Arc<FleetLan>, radio_sidecar: PathBuf) -> AuxUplinkSender {
    let (tx, rx) = mpsc::channel::<Outgoing>(QUEUE_DEPTH);
    let blocked_standby = Arc::new(AtomicU64::new(0));
    let partial_dropped = Arc::new(AtomicU64::new(0));
    let gate = standby::StandbyGate::new(radio_sidecar, blocked_standby.clone());
    tokio::spawn(run(rx, ports, gate, lan.clone(), partial_dropped.clone()));
    AuxUplinkSender {
        tx,
        blocked_standby,
        queue_full_dropped: Arc::new(AtomicU64::new(0)),
        partial_dropped,
        lan,
    }
}

/// Break a chunk that cannot fit one datagram into pieces that can.
///
/// A client's bytes can exceed the aux payload ceiling (a mission or parameter
/// burst), and such a chunk used to be handed to the encoder whole, rejected,
/// and dropped with a warning and no counter.
///
/// The split is on MAVLink frame boundaries, not arbitrary byte offsets: the
/// receiver splits an aux payload back into frames by their own headers, so
/// cutting mid-frame would deliver two fragments that each fail CRC and read as
/// line noise. Returns the pieces plus the trailing bytes after the last whole
/// frame, which the caller carries as its own piece when it fits a datagram
/// and otherwise drops and counts. A chunk that yields no whole frame is passed
/// through unchanged and left for the encoder to reject, because guessing at a
/// boundary is worse than an honest failure.
fn split_oversize(chunk: &[u8], room: usize) -> (Vec<&[u8]>, &[u8]) {
    if chunk.len() <= room {
        return (vec![chunk], &[]);
    }
    let frames = aux_mux::split_frames(chunk);
    if frames.is_empty() {
        return (vec![chunk], &[]);
    }
    let whole: usize = frames.iter().map(|f| f.len()).sum();
    (frames, &chunk[whole..])
}

/// How many of a client's bytes one datagram takes.
fn room(to: Option<DroneAddress>) -> usize {
    AUX_MAX_PAYLOAD - if to.is_some() { TO_DRONE_LEN } else { 0 }
}

/// Send `batch` to the drone `to`, or to every one.
async fn flush(
    sock: &UdpSocket,
    target: SocketAddr,
    to: Option<DroneAddress>,
    batch: &mut Vec<u8>,
) {
    if batch.is_empty() {
        return;
    }
    let datagram = match to {
        Some(drone) => {
            let payload = aux_mux::to_drone(drone, AuxChannel::Mavlink, batch);
            aux_mux::encode(AuxChannel::ToDrone, &payload)
        }
        None => aux_mux::encode(AuxChannel::Mavlink, batch),
    };
    match datagram {
        Some(datagram) => {
            if let Err(e) = sock.send_to(&datagram, target).await {
                tracing::warn!(error = %e, "aux_uplink_send_failed");
            }
        }
        None => tracing::warn!(len = batch.len(), "aux_uplink_encode_failed"),
    }
    batch.clear();
}

/// The pieces of `chunk` to batch: the frame-boundary split plus the trailing
/// remainder carried as its own piece when it fits one datagram of `room` bytes. A remainder
/// too large to carry is dropped and counted in `partial_dropped`.
fn pieces_to_send<'a>(chunk: &'a [u8], room: usize, partial_dropped: &AtomicU64) -> Vec<&'a [u8]> {
    let (mut pieces, remainder) = split_oversize(chunk, room);
    if !remainder.is_empty() {
        if remainder.len() <= room {
            pieces.push(remainder);
        } else {
            partial_dropped.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(len = remainder.len(), "aux_uplink_partial_dropped");
        }
    }
    pieces
}

async fn run(
    mut rx: mpsc::Receiver<Outgoing>,
    ports: UplinkPorts,
    mut gate: standby::StandbyGate,
    lan: Arc<FleetLan>,
    partial_dropped: Arc<AtomicU64>,
) {
    let mut lanes = match UdpSocket::bind(("127.0.0.1", 0)).await {
        Ok(sock) => Lanes::new(sock, ports),
        Err(e) => {
            tracing::error!(error = %e, "aux_uplink_bind_failed");
            return;
        }
    };
    loop {
        let due = lanes.due();
        let air = tokio::select! {
            next = rx.recv() => match next {
                Some((to, chunk)) => {
                    if !gate.admit(&chunk) {
                        continue;
                    }
                    lan.route(to, chunk)
                }
                None => break,
            },
            // A hotspot link that went down left commands for the radio.
            () = lan.handover_ready() => {
                let mut left = lan.route(None, Vec::new());
                left.retain(|(_, frames)| gate.admit(frames));
                left
            }
            () = async {
                match due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending().await,
                }
            } => {
                lanes.send_due(tokio::time::Instant::now()).await;
                continue;
            }
        };
        for (to, frames) in air {
            lanes.push(to, &frames, &partial_dropped).await;
        }
    }
    // Drain whatever the queue was holding before the channel closed rather
    // than discarding a client's last request on shutdown.
    lanes.send_all().await;
}

#[cfg(test)]
mod tests;

mod lanes;
mod standby;
