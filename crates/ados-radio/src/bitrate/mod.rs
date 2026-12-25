//! Closed-loop video bitrate + FEC + MCS controller.
//!
//! Watches the live link-quality stats and drives two independent ladders off
//! one 1 Hz sample:
//!
//! - the **bitrate/FEC ladder** ([`Hysteresis`] over [`DEFAULT_TIERS`]), stepped on what the
//!   receiver measured (loss, RSSI, how much FEC had to rebuild) and on the local
//!   transmit queue, which applies the rung's Reed-Solomon `(k, n)` to the live data
//!   plane and the rung's `bitrate_kbps` to the video encoder as a ceiling;
//! - the **SNR/MCS ladder** ([`crate::mcs_ladder`]), which tracks measured SNR up
//!   and down a five-rung modulation table under a configured cap.
//!
//! Both apply through the running `wfb_tx`'s management socket
//! ([`crate::tx_cmd`]) whenever it answers, and fall back to the historical
//! kill-and-respawn only when it does not — so the routine case costs no video
//! blackout instead of the 1-2 s a respawn costs.
//!
//! Exactly one radio knob is varied at runtime: the **MCS index**. Channel width
//! is pinned at 20 MHz and TX power is left to the adapter's own
//! ramp-until-accepted path. See [`crate::tx_cmd::PINNED_BANDWIDTH_MHZ`].
//!
//! The rung's bitrate is published to `ados-video` as a ceiling composed under
//! the hero/thumbnail profile (`min(profile, ceiling)`), so a degrading link
//! emits FEWER on-air bytes rather than more. The ceiling is also held to a
//! fixed share of what the live modulation and FEC ratio can carry, so a narrow
//! channel is never offered a rung it cannot fit.
//!
//! ON by default (`adaptive_bitrate_enabled` defaults true), flippable at
//! runtime through the command socket. When off, the loop still ticks at its
//! cadence so the snapshot surface stays populated for the `/api/video/config`
//! consumers, it never touches the data plane, and it clears the encoder ceiling
//! (an unarmed ladder must not clamp the encoder).
//!
//! While it is on, the ladder owns the FEC ratio and the ceiling: both are
//! compared with the rung every tick and re-applied when they differ, so a plane
//! that came up on another ratio does not keep it.
//!
//! Hysteresis (1 Hz sampling):
//! - **Step down** after 5 consecutive bad ticks: `loss > 5%`, `rssi < -75`, FEC
//!   rebuilding more than a third of what the rung's parity can carry, or a
//!   backed-up transmit queue. A degrading link is the urgent case. The MCS
//!   ladder is harsher still — 2 samples — because losing modulation margin
//!   shows up as a dead link, not a soft-degraded one.
//! - **Step up** after 30 consecutive clean receiver samples: `loss < 1%`,
//!   `rssi > -65` and little for FEC to rebuild. Conservative, to avoid
//!   ping-pong. Without a receiver report the rung holds; nothing local proves
//!   reception.
//! - **Step-down cooldown** 5 s, **step-up cooldown** 30 s, so the link settles
//!   on a new rung before the next decision.
//! - An intermediate sample (neither bad nor clean) decays both streaks toward
//!   zero so a marginal period triggers nothing.
//!
//! The rung itself outlives a radio group ([`LadderState`]): a respawn on a weak
//! link comes back on the rung the link was on.

mod controller;
mod tiers;

use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use ados_link_model::config::WfbConfig;
use ados_link_model::tiers::{BitrateTier, DEFAULT_TIERS};

use crate::video_queue::VideoQueue;

pub use controller::{resolve_sample, BitrateController, ResolvedSample, SampleSource};
pub use tiers::{Hysteresis, LinkSample, TierAction};

/// Step-down trip thresholds + the consecutive bad-sample count required.
const STEP_DOWN_LOSS_PCT: f64 = 5.0;
const STEP_DOWN_RSSI_DBM: f64 = -75.0;
const STEP_DOWN_REQUIRED_BAD_SAMPLES: u32 = 5;
/// The part of a rung's parity FEC may be using before the rung counts as
/// strained. At a third, random loss still decodes; a block starts failing near
/// the whole.
const STEP_DOWN_STRAIN_SHARE: f64 = 1.0 / 3.0;

/// Step-up trip thresholds + the consecutive clean-sample count required.
const STEP_UP_LOSS_PCT: f64 = 1.0;
const STEP_UP_RSSI_DBM: f64 = -65.0;
/// The part of the next rung's parity FEC may be using for a clean sample.
const STEP_UP_STRAIN_SHARE: f64 = STEP_DOWN_STRAIN_SHARE / 2.0;
/// Shared with the SNR/MCS ladder ([`crate::mcs_ladder`]), which climbs on the
/// same 30-sample patience against a 2-sample drop.
pub(crate) const STEP_UP_REQUIRED_CLEAN_SAMPLES: u32 = 30;

/// Minimum spacing between consecutive rung changes in each direction. Shared
/// with the SNR/MCS ladder so both ladders settle on the same schedule.
pub(crate) const STEP_DOWN_COOLDOWN: Duration = Duration::from_secs(5);
pub(crate) const STEP_UP_COOLDOWN: Duration = Duration::from_secs(30);

/// Default poll cadence (1 Hz).
const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(1);

/// The diagnostic snapshot the heartbeat reads onto `wfb-stats.json`. Carries
/// both halves of the loop: what the controller recommends and what it observed
/// actually take effect. Shared via [`SnapshotHandle`].
#[derive(Debug, Clone, Default)]
pub struct BitrateSnapshot {
    pub link_preset: String,
    pub adaptive_bitrate_enabled: bool,
    /// The encoder ceiling the controller wants: the rung's bitrate, held to
    /// what the live modulation and FEC ratio carry.
    pub recommended_bitrate_kbps: u32,
    pub tier_idx: usize,
    pub tier_name: &'static str,
    /// The data plane's LIVE Reed-Solomon ratio + MCS index, refreshed from the
    /// running process group each tick. Distinct from the configured values:
    /// after a runtime FEC/MCS/preset change (or an adaptive step) these reflect
    /// what `wfb_tx` is actually transmitting, so the heartbeat surfaces reality
    /// rather than the boot-time config.
    pub fec_k: u8,
    pub fec_n: u8,
    pub mcs_index: u8,
    /// The SNR the MCS ladder last decided on, in dB. Surfaced beside
    /// `mcs_index` so the operator sees *why* a rung is live, not just which —
    /// the "auto (MCS N at X dB)" readout the settings page renders.
    pub snr_db: f64,
    /// The configured ceiling on the MCS ladder's top rung. Without it the
    /// operator cannot tell a link-limited rung from a policy-limited one.
    pub mcs_ladder_cap: u8,
    /// The encoder bitrate `ados-video` reports actually running, in kbps —
    /// `min(profile nominal, ladder ceiling)` as resolved on that side. `None`
    /// means `ados-video` published no state (service down, or no pipeline on
    /// this node), which is deliberately distinct from "running unclamped": an
    /// unreachable encoder must not render as a healthy one.
    pub encoder_bitrate_kbps: Option<u32>,
    /// How the live FEC/MCS changes were applied. `tx_cmd_applies` used the
    /// `wfb_tx` management socket (no video gap); `respawn_applies` fell back to
    /// kill-and-respawn (a 1-2 s gap). A rig where the second counter grows is a
    /// rig where `-C` never reached the transmitter.
    pub tx_cmd_applies: u64,
    pub respawn_applies: u64,
    /// Management-socket attempts that failed and forced a respawn.
    pub tx_cmd_failures: u64,
    /// Which measurement drove this tick: this node's own receiver, the peer's
    /// report of what it decoded, or nothing. Without it a rung held for want
    /// of any signal is indistinguishable from one chosen on a good sample.
    pub sample_source: &'static str,
    /// The packet loss the sample in [`Self::sample_source`] actually carries,
    /// or `None` when no usable measurement exists.
    ///
    /// On a transmit-only drone this is the ONLY loss figure that means
    /// anything. The node's own counters are the permanent no-measurement
    /// sentinel — a single radio in monitor mode cannot capture its own
    /// injected frames — so every surface gated on them showed nothing, and
    /// the loss the ground station had already measured and sent back stopped
    /// at the ladder that consumed it. Carried here so a drone can report the
    /// loss its receiver measured for it.
    pub sample_loss_percent: Option<f64>,
}

impl BitrateSnapshot {
    /// The initial snapshot before the controller has acted: rung 0's bitrate
    /// and the configured trio (the data plane comes up on the config values).
    fn initial(cfg: &WfbConfig, tiers: &[BitrateTier], starting_idx: usize) -> Self {
        let idx = starting_idx.min(tiers.len().saturating_sub(1));
        let tier = &tiers[idx];
        Self {
            link_preset: cfg.wfb_link_preset.clone(),
            adaptive_bitrate_enabled: cfg.adaptive_bitrate_enabled,
            recommended_bitrate_kbps: tier.bitrate_kbps,
            tier_idx: idx,
            tier_name: tier.name,
            fec_k: cfg.fec_k,
            fec_n: cfg.fec_n,
            mcs_index: cfg.mcs_index,
            // No sample yet: 0.0 is the same no-measurement sentinel `LinkStats`
            // starts at, and the sidecar gates it behind a real decode.
            snr_db: 0.0,
            sample_source: SampleSource::None.as_str(),
            sample_loss_percent: None,
            mcs_ladder_cap: ados_link_model::mcs::clamp_cap(cfg.adaptive_mcs_max),
            encoder_bitrate_kbps: None,
            tx_cmd_applies: 0,
            respawn_applies: 0,
            tx_cmd_failures: 0,
        }
    }
}

/// Shared handle to the controller snapshot (mirrors the `LinkStats` share).
pub type SnapshotHandle = Arc<Mutex<BitrateSnapshot>>;

/// Construct the shared snapshot handle, seeded from config + the ladder.
pub fn new_snapshot(cfg: &WfbConfig) -> SnapshotHandle {
    Arc::new(Mutex::new(BitrateSnapshot::initial(cfg, &DEFAULT_TIERS, 0)))
}

/// Shared, runtime-flippable adaptive-controller enable flag.
///
/// The controller reads this each tick instead of a fixed bool so the operator
/// command socket's auto/manual tier toggle takes effect live: `auto` arms the
/// flag (the controller resumes stepping FEC/MCS on link quality), `manual`
/// clears it (the operator's pinned trio stands).
pub type EnabledHandle = Arc<AtomicBool>;

/// What the ladder keeps for the life of the service, handed to the controller
/// of every radio-group generation.
#[derive(Debug, Clone)]
pub struct LadderState {
    pub enabled: EnabledHandle,
    /// The rung in force.
    tier_idx: Arc<AtomicUsize>,
    /// The video queue's size, which follows the ceiling.
    pub video_queue: VideoQueue,
}

impl LadderState {
    /// The top rung, enabled as configured.
    pub fn new(cfg: &WfbConfig) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(cfg.adaptive_bitrate_enabled)),
            tier_idx: Arc::default(),
            video_queue: VideoQueue::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn snapshot_seeds_from_config_and_top_rung() {
        let cfg = WfbConfig {
            wfb_link_preset: "balanced".to_string(),
            adaptive_bitrate_enabled: true,
            ..WfbConfig::default()
        };
        let snap = BitrateSnapshot::initial(&cfg, &DEFAULT_TIERS, 0);
        assert_eq!(snap.link_preset, "balanced");
        assert!(snap.adaptive_bitrate_enabled);
        assert_eq!(snap.recommended_bitrate_kbps, 4000);
        assert_eq!(snap.tier_idx, 0);
        assert_eq!(snap.tier_name, "high");
        // The live trio seeds from the configured values until the first tick.
        assert_eq!(snap.fec_k, 8);
        assert_eq!(snap.fec_n, 12);
        assert_eq!(snap.mcs_index, 1);
        // The ladder cap comes from config, clamped; no measurement yet, and no
        // encoder state observed yet (which is NOT the same as "no ceiling").
        assert_eq!(
            snap.mcs_ladder_cap,
            ados_link_model::mcs::DEFAULT_LADDER_MAX_MCS
        );
        assert_eq!(snap.snr_db, 0.0);
        assert!(snap.encoder_bitrate_kbps.is_none());
        assert_eq!(snap.tx_cmd_applies, 0);
        assert_eq!(snap.respawn_applies, 0);
    }

    /// An out-of-range configured cap is clamped into the snapshot, so the panel
    /// never advertises a rung the ladder will not select.
    #[test]
    fn snapshot_clamps_an_out_of_range_ladder_cap() {
        let cfg = WfbConfig {
            adaptive_mcs_max: 7,
            ..WfbConfig::default()
        };
        let snap = BitrateSnapshot::initial(&cfg, &DEFAULT_TIERS, 0);
        assert_eq!(snap.mcs_ladder_cap, ados_link_model::mcs::LADDER_MAX_MCS);
    }

    #[test]
    fn the_ladder_starts_as_configured_on_the_top_rung() {
        for on in [true, false] {
            let ladder = LadderState::new(&WfbConfig {
                adaptive_bitrate_enabled: on,
                ..WfbConfig::default()
            });
            assert_eq!(ladder.enabled.load(Ordering::Relaxed), on);
            assert_eq!(ladder.tier_idx.load(Ordering::Relaxed), 0);
        }
    }
}
