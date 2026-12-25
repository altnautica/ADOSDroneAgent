//! The 1 Hz sampling loop and the actuation half of the adaptive controller.
//!
//! Owns the I/O the two ladders ([`super::tiers`] and [`crate::mcs_ladder`])
//! deliberately do not: reading the peer's link report, driving the data plane
//! through its [`PlaneHandle`], publishing the encoder bitrate ceiling to
//! `ados-video`, and refreshing the heartbeat snapshot.

use ados_protocol::shutdown::Shutdown;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ados_link_model::encoder::EncoderState;
use ados_protocol::paths;

use crate::mcs_ladder::McsLadder;
use crate::process::PlaneHandle;
use crate::watchdog::CounterHandle;
use ados_link_model::mcs;

use super::{
    Hysteresis, LadderState, SnapshotHandle, TierAction, DEFAULT_TICK_INTERVAL, DEFAULT_TIERS,
};

mod ceiling;
mod sample;

use ceiling::*;
pub use sample::*;

/// The closed-loop bitrate + FEC + MCS controller of one radio group.
pub struct BitrateController {
    /// The service-lifetime half: the enable flag (shared with the command
    /// socket, read each tick), the rung and the video queue's size.
    ladder: LadderState,
    hysteresis: Hysteresis,
    /// The SNR-tracking modulation ladder. The only radio knob varied at runtime.
    mcs: McsLadder,
    /// The encoder bitrate ceiling this controller last successfully published.
    /// Starts `None`, which is exactly `ados-video`'s boot state, so the two
    /// agree before the first tick and no spurious apply is issued.
    asserted_ceiling_kbps: Option<u32>,
    /// Backoff state for failed ceiling publishes. See [`CeilingRetry`].
    ceiling_retry: CeilingRetry,
    encoder_sock: PathBuf,
    encoder_sidecar: PathBuf,
    /// Where the receiving peer's link report lands.
    feedback_sidecar: PathBuf,
}

/// The clocks one tick reads: monotonic for the streaks and cooldowns, wall
/// clock for the age of the peer's report.
#[derive(Debug, Clone, Copy)]
struct TickTime {
    now: Instant,
    unix_ms: u64,
}

impl TickTime {
    fn read() -> Self {
        Self {
            now: Instant::now(),
            unix_ms: now_unix_ms(),
        }
    }
}

impl BitrateController {
    /// Build a controller over the default ladder, on the rung `ladder` is on,
    /// with the MCS ladder capped at `mcs_cap` and believing the transmitter
    /// came up on `starting_mcs` (what the data plane was actually spawned
    /// with).
    pub fn new(ladder: LadderState, mcs_cap: u8, starting_mcs: u8) -> Self {
        let rung = ladder.tier_idx.load(Ordering::Relaxed);
        Self {
            hysteresis: Hysteresis::new(&DEFAULT_TIERS, rung),
            ladder,
            mcs: McsLadder::new(mcs_cap, starting_mcs),
            asserted_ceiling_kbps: None,
            ceiling_retry: CeilingRetry::default(),
            encoder_sock: paths::video_encoder_sock(),
            encoder_sidecar: paths::video_profile_json(),
            feedback_sidecar: paths::link_feedback_json(),
        }
    }

    /// Run the controller until `cancel` fires.
    ///
    /// Each tick reads the receiving peer's link report, folds it through both
    /// ladders, and — only when enabled — applies the results to the data plane.
    /// The snapshot is refreshed every tick (even when disabled) so the heartbeat
    /// surface stays current.
    pub async fn run(
        mut self,
        proc: PlaneHandle,
        snapshot: SnapshotHandle,
        counters: CounterHandle,
        cancel: Shutdown,
    ) {
        tracing::info!(
            enabled = self.ladder.enabled.load(Ordering::Relaxed),
            tier = self.hysteresis.tier().name,
            mcs = self.mcs.current(),
            mcs_cap = self.mcs.cap(),
            "bitrate_controller_started"
        );
        loop {
            tokio::select! {
                _ = tokio::time::sleep(DEFAULT_TICK_INTERVAL) => {
                    self.tick(&proc, &snapshot, &counters, TickTime::read()).await;
                }
                _ = cancel.wait() => {
                    tracing::info!("bitrate_controller_stopped");
                    return;
                }
            }
        }
    }

    /// One control tick: sample → decide → (when enabled) actuate → snapshot →
    /// reconcile the encoder ceiling.
    ///
    /// The encoder reconcile is deliberately **last**. Applying a ceiling can
    /// cost an encoder respawn, and `ados-video` is allowed several seconds to
    /// confirm one; doing it before the radio actuation would let a slow encoder
    /// delay a step-down on a degrading link, and doing it before the snapshot
    /// would stall the heartbeat surface. Last means the only thing a slow
    /// encoder delays is the *next* sample, which is safe: a later sample just
    /// makes both streaks take longer to trip.
    async fn tick(
        &mut self,
        proc: &PlaneHandle,
        snapshot: &SnapshotHandle,
        counters: &CounterHandle,
        at: TickTime,
    ) {
        // The receiving peer measures the downlink and reports it on the aux
        // lane; that report is the only measurement of reception there is.
        let peer = ados_protocol::link_feedback::read_sidecar_from(&self.feedback_sidecar);
        let sample = resolve_sample(peer.as_ref(), at.unix_ms);

        let enabled = self.ladder.enabled.load(Ordering::Relaxed);
        if enabled {
            let backpressured = counters.lock().await.tx_video_backpressured;
            self.step_tier(&sample, backpressured, at.now);
            self.reconcile_fec(proc).await;
            self.step_mcs(proc, &sample, at.now).await;
        }

        let (fec, mcs_index, phy, applies) = {
            let p = proc.lock().await;
            (p.data_fec(), p.data_mcs(), p.data_phy(), p.apply_counters())
        };

        // The ceiling the ladder wants live. `None` when disabled: the ceiling is
        // the adaptive ladder's clamp, so an unarmed ladder must not clamp the
        // encoder at all — flipping to manual un-clamps it on the next tick.
        let tier = self.hysteresis.tier();
        let ceiling = carried_ceiling_kbps(
            tier.bitrate_kbps,
            mcs_index,
            &phy.unwrap_or(self.mcs.phy()),
            fec,
        );
        let want_ceiling = enabled.then_some(ceiling);

        // Cheap sidecar read (no socket), used both for the snapshot and to decide
        // whether the ceiling needs republishing.
        let observed = ados_link_model::encoder::read_state_from(&self.encoder_sidecar);
        let encoder_kbps = observed.as_ref().map(|s| s.bitrate_kbps);
        self.ladder
            .video_queue
            .set_rate_kbps(want_ceiling.or(encoder_kbps).unwrap_or(ceiling));

        {
            let mut snap = snapshot.lock().await;
            snap.adaptive_bitrate_enabled = enabled;
            snap.recommended_bitrate_kbps = ceiling;
            snap.tier_idx = self.hysteresis.current_tier_idx();
            snap.tier_name = tier.name;
            (snap.fec_k, snap.fec_n) = fec;
            snap.mcs_index = mcs_index;
            snap.snr_db = sample.snr_db;
            snap.mcs_ladder_cap = self.mcs.cap();
            snap.encoder_bitrate_kbps = encoder_kbps;
            snap.tx_cmd_applies = applies.tx_cmd;
            snap.respawn_applies = applies.respawn;
            snap.tx_cmd_failures = applies.tx_cmd_failed;
            snap.sample_source = sample.source.as_str();
            // Only a real sample carries a loss figure; without one the number
            // in `sample` is a placeholder that would read as a clean link.
            snap.sample_loss_percent = sample.link().map(|s| s.loss_percent);
        }

        self.reconcile_encoder_ceiling(want_ceiling, observed.as_ref())
            .await;
    }

    /// Ladder 1: bitrate + FEC. Decides the rung and keeps it for the next
    /// radio-group generation; [`Self::reconcile_fec`] applies it.
    fn step_tier(&mut self, sample: &ResolvedSample, backpressured: bool, now: Instant) {
        if self.hysteresis.decide(sample.link(), backpressured, now) == TierAction::Hold {
            return;
        }
        self.ladder
            .tier_idx
            .store(self.hysteresis.current_tier_idx(), Ordering::Relaxed);
        let tier = self.hysteresis.tier();
        tracing::info!(
            tier = tier.name,
            reason = self.hysteresis.last_action_reason(),
            fec_k = tier.fec_k,
            fec_n = tier.fec_n,
            bitrate_kbps = tier.bitrate_kbps,
            "bitrate_tier_change"
        );
    }

    /// Put the data plane on the rung's FEC ratio when it is on another one:
    /// after a step, after a respawn, after a manual pin was released, or after
    /// an apply that failed.
    async fn reconcile_fec(&self, proc: &PlaneHandle) {
        let tier = self.hysteresis.tier();
        let mut p = proc.lock().await;
        if p.data_fec() != tier.fec() && !p.set_fec(tier.fec_k, tier.fec_n).await {
            tracing::warn!(tier = tier.name, "bitrate_tier_set_fec_failed");
        }
    }

    /// Ladder 2: modulation, on SNR. The only radio knob varied at runtime.
    ///
    /// Without a usable report it falls back to its floor rung. Feedback most
    /// often stops because the link got worse, and the floor is the rung a weak
    /// link can still carry; holding a high rung would keep the downlink dead at
    /// range. It climbs again only on real samples.
    async fn step_mcs(&mut self, proc: &PlaneHandle, sample: &ResolvedSample, now: Instant) {
        // Track reality before deciding. A channel hop, a watchdog respawn or an
        // operator `set_mcs` moves the live rung behind the ladder's back, and a
        // decision computed against a rung that is not on the air is wrong in
        // both directions.
        let (live_mcs, phy) = {
            let p = proc.lock().await;
            (p.data_mcs(), p.data_phy())
        };
        self.mcs.observe(live_mcs);
        if let Some(phy) = phy {
            self.mcs.set_phy(phy);
        }
        let step = match sample.source {
            SampleSource::Peer => self.mcs.decide(sample.snr_db, now),
            SampleSource::None => self.mcs.decide_no_sample(now),
        };
        let Some(mcs) = step else { return };
        tracing::info!(
            mcs,
            snr_db = sample.snr_db,
            cap = self.mcs.cap(),
            phy_mbps = mcs::phy_mbps(mcs, &self.mcs.phy()),
            reason = self.mcs.last_reason(),
            "mcs_ladder_step"
        );
        // Re-sync from the live value either way: a failed apply rolls the
        // retained index back, and a driver that accepted the command but
        // ignored the rung would otherwise be papered over.
        let (applied, live) = {
            let mut p = proc.lock().await;
            (p.set_mcs(mcs).await, p.data_mcs())
        };
        if !applied || live != mcs {
            tracing::warn!(
                requested = mcs,
                live,
                applied,
                "mcs_ladder_step_not_applied"
            );
        }
        self.mcs.observe(live);
    }
}

#[cfg(test)]
mod tests;
