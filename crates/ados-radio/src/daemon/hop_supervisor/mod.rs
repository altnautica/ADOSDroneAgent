//! FHSS hop supervisor + the always-on control-plane proof listener + presence
//! beacon emitter, plus the Contract E hop/peer sidecar writers and the reactive
//! hop decision.
//!
//! A dedicated 5810 listener decodes the control plane (HopAck + the peer's
//! PresenceBeacon) and drives the shared `HopState`; the hop loop announces a
//! target, waits for the matching ACK, then executes the channel change. The
//! presence-beacon emitter and the proof-only listener cover the
//! `auto_hop_enabled: false` case so the received-side lock proof works
//! regardless of hop config.

use ados_protocol::shutdown::Shutdown;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::backend::DynBackend;
use crate::radio_cmd::{HopVerdict, ManualHopRequest};
use crate::reg_gate::Posture;
use ados_link_model::hop::caps::{parse_radio_caps, CapsExchange};
use ados_link_model::hop::{
    build_hop_announce, build_presence_beacon, delay_until_ms, hop_announce_interval,
    hop_announce_rounds, now_unix_ms, parse_hop_ack, parse_presence_beacon, HopState, HopTrigger,
    HOP_ACK_PORT, HOP_COUNTDOWN, PRESENCE_INTERVAL,
};
use ados_link_model::link_proof::RxProof;
use ados_link_model::link_quality::LinkStats;

use ados_link_model::config::WfbConfig;

mod caps;
mod channel_move;
mod execute;
mod keyed;
mod presence;
mod radio;
mod reactive;
mod sidecars;

/// The attribute an implementation of [`ControlPlane`] / [`HopRadio`] needs.
pub use async_trait::async_trait;
pub use caps::caps_leader_on;
pub(crate) use caps::run_caps_leader;
pub(crate) use channel_move::run_channel_moves;
pub use channel_move::{serve_moves, MoveContext, ANSWER_GRACE, ANSWER_WINDOW};
use execute::*;
pub use keyed::{keyed_hopper, keyed_schedule, BackendRadio, KeyedRadio};
pub use presence::emit_presence_beacons_on;
use presence::*;
pub(crate) use presence::{emit_presence_beacons, proof_only_listener};
pub use radio::{ControlPlane, HopRadio};
use radio::{LiveRadio, LoopbackControl};
use reactive::InterferenceWatch;
pub(crate) use sidecars::write_hop_key_unavailable;
use sidecars::*;

/// Peer-beacon freshness window: skip the periodic scan when the peer was heard
/// within this many seconds (the scan locks the radio and drops TX frames). Kept
/// below `PEER_STALE_SECS` (25 s) so a real periodic-scan window exists: a scan
/// only runs when the peer is going quiet (heard between this window and the
/// stale threshold) but the link is still considered up by `can_hop`. With this
/// at or above the stale threshold the periodic path was unreachable — `can_hop`
/// already required a non-stale peer, which is always fresher than the skip
/// window, so every tick hit the skip and the periodic hop never executed.
pub(crate) const PEER_FRESH_SKIP_SECS: f64 = 12.0;

/// Take the radio for a scan from the channel it is on, which is returned;
/// `None` while a channel move has it.
async fn begin_scan(state: &tokio::sync::Mutex<HopState>) -> Option<u8> {
    let mut s = state.lock().await;
    s.begin_hop().then_some(s.channel)
}

/// Decide an operator-initiated manual hop request's verdict. Pure (no I/O), so
/// every rejection path is unit-testable without standing up the supervisor.
///
/// Order matches the contract: not paired → no peer → mid-bind → channel not in
/// the regulatory-enabled set → accepted. `peer_ready` is "a peer has been seen
/// and is not stale" (the GS must be reachable to ACK + follow the announce).
/// `enabled` is the regulatory-permitted set the supervisor holds; `None` (or an
/// empty set) means "could not determine" → do not restrict (the same gate the
/// reactive/periodic hop target filter uses).
pub(crate) fn manual_hop_verdict(
    target: u8,
    paired: bool,
    mid_bind: bool,
    peer_ready: bool,
    enabled: Option<&std::collections::BTreeSet<u8>>,
) -> HopVerdict {
    if !paired {
        return HopVerdict::Rejected {
            reason: "not paired",
        };
    }
    if !peer_ready {
        return HopVerdict::Rejected { reason: "no peer" };
    }
    if mid_bind {
        return HopVerdict::Rejected { reason: "mid-bind" };
    }
    // The regulatory-enabled set forbids channels that would split the pair onto
    // divergent frequencies (`iw set channel` -22). An empty/None set means the
    // wiphy list was unreadable → do not restrict.
    if let Some(set) = enabled {
        if !set.is_empty() && !set.contains(&target) {
            return HopVerdict::Rejected {
                reason: "invalid channel",
            };
        }
    }
    HopVerdict::Accepted { channel: target }
}

/// FHSS hop supervisor on the drone's own radio: binds the announce socket
/// (retried until it binds) and runs [`run_hop_loop`] over [`LiveRadio`], which
/// retunes and restarts through `backend` under `region`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_hop_supervisor(
    iface: &str,
    cfg: &WfbConfig,
    backend: DynBackend,
    region: Posture,
    pair_key: &[u8; 32],
    device_id: &str,
    link: Arc<tokio::sync::Mutex<LinkStats>>,
    enabled_channels: Arc<BTreeSet<u8>>,
    restart_count: Arc<AtomicU64>,
    rx_proof: RxProof,
    proof_reference: Instant,
    operating_channel: Arc<AtomicU64>,
    state: Arc<tokio::sync::Mutex<HopState>>,
    caps: Arc<CapsExchange>,
    manual_rx: tokio::sync::mpsc::Receiver<ManualHopRequest>,
    cancel: Shutdown,
) {
    let Some(control) = LoopbackControl::bind(iface, backend.clone(), &cancel).await else {
        return;
    };
    let radio = Arc::new(LiveRadio {
        control,
        cfg: cfg.clone(),
        backend,
        region,
    });
    let ctx = HopContext {
        cfg: cfg.clone(),
        pair_key: *pair_key,
        device_id: device_id.to_string(),
        link,
        enabled_channels,
        restart_count,
        rx_proof,
        proof_reference,
        operating_channel,
        state,
        caps,
    };
    run_hop_loop(radio, ctx, manual_rx, cancel).await;
}

/// What one hop-supervisor generation shares with the rest of the radio
/// service.
pub struct HopContext {
    pub cfg: WfbConfig,
    /// The hop/presence pair key.
    pub pair_key: [u8; 32],
    /// This rig's device-id, for the self-beacon drop.
    pub device_id: String,
    /// The live uplink stats the reactive trigger reads.
    pub link: Arc<tokio::sync::Mutex<LinkStats>>,
    /// The regulatory-permitted channel set; empty means unknown (do not
    /// restrict).
    pub enabled_channels: Arc<BTreeSet<u8>>,
    /// Radio-group respawns since service start.
    pub restart_count: Arc<AtomicU64>,
    /// The received-side proof a verified return frame records.
    pub rx_proof: RxProof,
    pub proof_reference: Instant,
    /// The channel the heartbeat reports as operating.
    pub operating_channel: Arc<AtomicU64>,
    /// Process-lifetime hop state (created above the respawn loop), so a
    /// whole-group respawn keeps the committed hop and the peer record instead
    /// of resetting to the rendezvous home.
    pub state: Arc<tokio::sync::Mutex<HopState>>,
    /// Where the listener records the peer's verified RadioCaps.
    pub caps: Arc<CapsExchange>,
}

/// FHSS hop supervisor. A dedicated 5810 listener decodes the control plane
/// (HopAck + the peer's PresenceBeacon) and drives the shared `HopState`; the
/// hop loop announces a target, waits for the matching ACK, then executes the
/// channel change. Writes `hop-supervisor.json` (5 s) + `peer-presence.json`.
pub async fn run_hop_loop<R: HopRadio>(
    radio: Arc<R>,
    ctx: HopContext,
    mut manual_rx: tokio::sync::mpsc::Receiver<ManualHopRequest>,
    cancel: Shutdown,
) {
    let HopContext {
        cfg,
        pair_key,
        device_id,
        link,
        enabled_channels,
        restart_count,
        rx_proof,
        proof_reference,
        operating_channel,
        state,
        caps,
    } = ctx;
    let cfg = &cfg;
    // The unattended periodic-execution path is opt-in (off by default). The
    // reactive hop + the GS-coordinated follow run regardless; this only gates the
    // time-based periodic scan+hop and drives the honest sidecar `enabled` flag.
    let periodic_hop_enabled = cfg.auto_hop_enabled && cfg.periodic_hop_enabled;
    // None when the adapter's reg domain could not be read (do not restrict);
    // Some(&set) drives the hop-target intersection + the sidecar field.
    let enabled_opt: Option<&BTreeSet<u8>> =
        (!enabled_channels.is_empty()).then(|| enabled_channels.as_ref());

    // ── Control-plane listener on 5810: HopAck vs PresenceBeacon ──────────
    let Some(ack_port) = bind_return_port(&*radio, &cancel).await else {
        return;
    };
    // The listener and the sidecar writer live exactly as long as this
    // supervisor: dropping the set aborts them. The service aborts the
    // supervisor on every radio-group respawn without firing `cancel`, and a
    // listener that outlived it kept the return port bound, so every later
    // generation retried the bind forever and never hopped, returned home or
    // answered a manual hop again.
    let mut children = tokio::task::JoinSet::new();
    // Acked target channels flow from the listener to the hop loop.
    let (ack_tx, ack_rx) = tokio::sync::mpsc::channel::<u8>(8);
    children.spawn(listen_return(
        radio.clone(),
        ack_port,
        pair_key,
        device_id.clone(),
        state.clone(),
        rx_proof,
        proof_reference,
        ack_tx,
        caps.clone(),
        cancel.clone(),
    ));

    // ── hop-supervisor.json writer (5 s) ──────────────────────────────────
    let hb_radio = radio.clone();
    let hb_state = state.clone();
    let hb_cancel = cancel.clone();
    let hb_cfg = cfg.clone();
    let hb_enabled = enabled_channels.clone();
    children.spawn(async move {
        let mut t = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = t.tick() => write_hop_supervisor_json(
                    &*hb_radio,
                    &hb_state,
                    &hb_cfg,
                    &hb_enabled,
                    periodic_hop_enabled,
                ).await,
                _ = hb_cancel.wait() => break,
            }
        }
    });

    // Floor the hop period at 15 s. A periodic hop runs a live channel scan that
    // locks the radio for several seconds and drops wfb_tx frames, so an operator
    // (or a bad config) asking for a very short period would starve the video
    // link; a 0 would also panic `interval`. The floor caps the scan rate while
    // leaving longer configured periods untouched.
    const HOP_PERIOD_FLOOR_SECS: u64 = 15;
    let hop_period_secs = (cfg.hop_period_seconds as u64).max(HOP_PERIOD_FLOOR_SECS);
    let mut hop_tick = tokio::time::interval(Duration::from_secs(hop_period_secs));
    let mut stale_tick = tokio::time::interval(Duration::from_secs(5));
    // The receivers report once a second.
    let mut sample_tick = tokio::time::interval(Duration::from_secs(1));
    for tick in [&mut stale_tick, &mut sample_tick] {
        // A hop takes seconds; the ticks it held up are not owed.
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    }
    let mut interference = InterferenceWatch::new(
        cfg.hop_loss_threshold_percent as f64,
        cfg.hop_rssi_threshold_dbm as f64,
    );
    let mut hopper = Hopper {
        radio: radio.clone(),
        state: state.clone(),
        ack_rx,
        pair_key,
        device_id,
        restart_count,
        arrival: tokio::task::JoinSet::new(),
    };

    loop {
        // `biased`: the arms are polled in this fixed order, so one sequence of
        // inputs gives one schedule (the deterministic simulation replays a seed
        // byte for byte). Every arm is a periodic tick or a rare request, so
        // the fixed order starves none.
        tokio::select! {
            biased;
            // The uplink's own reception: every interval that decoded is the
            // peer heard on this channel, and one sample of the channel.
            _ = sample_tick.tick() => {
                let now = tokio::time::Instant::now().into_std();
                let heard = interference.observe(&*link.lock().await, now);
                if heard {
                    state.lock().await.on_peer_heard();
                }
                if caps.keyed_active() {
                    // These samples span many channels.
                    interference.clear();
                }
            }
            _ = hop_tick.tick() => {
                // Keyed hopping owns the channel while it runs.
                if caps.keyed_active() {
                    continue;
                }
                // Never change channel while a bind owns the adapter: the bind
                // stops the normal wfb unit so its bind profile can own the radio
                // exclusively, and a racing iw-channel + wfb_tx restart would
                // corrupt the bind key exchange. The sentinel is a cheap sync
                // file read, so no socket round-trip on this hot tick.
                if radio.bind_active() {
                    continue;
                }
                // The unattended periodic-execution path is opt-in: it stays off
                // until the GS-coordinated follow is proven on a two-node rig. The
                // reactive hop + the GS follow are unaffected by this gate.
                if !periodic_hop_enabled {
                    continue;
                }
                if !state.lock().await.can_hop() {
                    continue;
                }
                // Skip the periodic scan while the peer is fresh: the scan locks
                // the radio for several seconds and drops wfb_tx frames, so on a
                // healthy link the rescan is pure waste. A reactive scan (the
                // other arm) always runs.
                if state.lock().await.peer_fresh_within(PEER_FRESH_SKIP_SECS) {
                    continue;
                }
                let Some(cur) = begin_scan(&state).await else {
                    continue;
                };
                // Scan live for the quietest enabled in-band channel (rotates if
                // the scan is flat, e.g. monitor mode rejected it).
                let target = radio.pick_hop_target(cur, enabled_opt).await;
                // The scan can strand the iface in managed mode on some drivers;
                // re-assert monitor mode + retune regardless of whether a hop
                // follows so wfb_tx keeps injecting.
                radio.restore_monitor_if_needed(cur).await;
                if target == cur {
                    state.lock().await.start_cooldown();
                    continue;
                }
                hopper.hop(target, HopTrigger::Periodic).await;
            }
            // Reactive trigger + peer-stale return-to-home (every 5 s).
            _ = stale_tick.tick() => {
                // Suppress all actuation during a bind, same as the periodic arm,
                // and while keyed hopping owns the channel.
                if radio.bind_active() || caps.keyed_active() {
                    continue;
                }
                // Reactive: the channel is interfered with, and the last attempt
                // is long enough ago.
                let now = tokio::time::Instant::now().into_std();
                let due = interference.hop_due(now) && state.lock().await.reactive_allowed();
                let scan = if due { begin_scan(&state).await } else { None };
                if let Some(cur) = scan {
                    let target = radio.pick_hop_target(cur, enabled_opt).await;
                    radio.restore_monitor_if_needed(cur).await;
                    if target == cur {
                        // The scan alone cost seconds of video: it waits out the
                        // cooldown too.
                        state.lock().await.start_cooldown();
                    } else {
                        tracing::info!(target, "hop_reactive_trigger");
                        hopper.hop(target, HopTrigger::Reactive).await;
                    }
                    interference.clear();
                }

                // Re-read the sentinel: the reactive hop above can take seconds,
                // and a bind that opened meanwhile owns the adapter.
                if state.lock().await.should_return_home() && !radio.bind_active() {
                    hopper.return_home().await;
                }

                // Keep the shared operating channel in sync with the hop state's
                // current channel, so the heartbeat's `operating_channel` field
                // reflects a committed move. It equals the rendezvous home until a
                // hop changes it (and returns to home on the return-home path).
                operating_channel.store(state.lock().await.channel as u64, Ordering::Relaxed);
            }
            // Operator-initiated coordinated hop from the radio command socket.
            // Validate (paired / peer present / not mid-bind / channel in the
            // enabled set), REPLY to the requester immediately, then on
            // acceptance drive the hop through the EXISTING announce path so the
            // GS follows. The reply is sent before the multi-second announce so
            // the socket connection never blocks on the air handshake.
            maybe_req = manual_rx.recv() => {
                let Some(req) = maybe_req else {
                    // The sender dropped (the command socket task ended). Stop
                    // polling this arm by swapping in a never-ready receiver so
                    // the select keeps serving the other arms.
                    let (_tx, never) = tokio::sync::mpsc::channel::<ManualHopRequest>(1);
                    manual_rx = never;
                    continue;
                };
                let target = req.channel;
                let verdict = {
                    let s = state.lock().await;
                    manual_hop_verdict(
                        target,
                        radio.paired(),
                        radio.bind_active(),
                        s.peer().is_some() && !s.peer_is_stale(),
                        enabled_opt,
                    )
                };
                // Keyed hopping owns the channel while it runs: a manual hop is
                // refused rather than fought over.
                let verdict = if caps.keyed_active() {
                    HopVerdict::Rejected {
                        reason: "keyed hopping",
                    }
                } else if state.lock().await.hopping_off() {
                    // Nobody would ack the announce.
                    HopVerdict::Rejected {
                        reason: "the ground station keeps to fixed channels",
                    }
                } else {
                    verdict
                };
                // Reply BEFORE the announce so the socket returns promptly. A
                // dropped receiver (the client hung up) is fine — the hop still
                // runs on acceptance.
                let accepted = matches!(verdict, HopVerdict::Accepted { .. });
                let _ = req.reply.send(verdict);
                if accepted {
                    tracing::info!(target, "hop_manual_trigger");
                    // Re-assert monitor + retune is folded into the hopper's
                    // set_channel; the manual path uses the SAME announce + ACK +
                    // dwell-sync as the periodic/reactive paths (never bypassed).
                    hopper.hop(target, HopTrigger::Manual).await;
                    operating_channel.store(state.lock().await.channel as u64, Ordering::Relaxed);
                }
            }
            _ = cancel.wait() => {
                children.abort_all();
                return;
            }
        }
    }
}

#[cfg(test)]
mod hopping_off_tests;
#[cfg(test)]
mod tests;
