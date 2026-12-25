//! The bitrate/FEC rung ladder and its hysteresis.
//!
//! Pure: no I/O, no clock reads (`now` is injected), so the whole decision is
//! unit-testable. [`super::controller`] owns the sampling loop and the actuation.

use std::time::Instant;

use super::{
    STEP_DOWN_COOLDOWN, STEP_DOWN_LOSS_PCT, STEP_DOWN_REQUIRED_BAD_SAMPLES, STEP_DOWN_RSSI_DBM,
    STEP_DOWN_STRAIN_SHARE, STEP_UP_COOLDOWN, STEP_UP_LOSS_PCT, STEP_UP_REQUIRED_CLEAN_SAMPLES,
    STEP_UP_RSSI_DBM, STEP_UP_STRAIN_SHARE,
};

/// One rung of the bitrate / FEC ladder. `fec_k`/`fec_n` drive the `wfb_tx`
/// Reed-Solomon configuration; `bitrate_kbps` is applied to the video encoder as
/// a ceiling (see [`BitrateController`](super::BitrateController)), so a degrading link emits FEWER on-air
/// bytes rather than more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitrateTier {
    pub name: &'static str,
    pub bitrate_kbps: u32,
    pub fec_k: u8,
    pub fec_n: u8,
}

impl BitrateTier {
    /// The rung's Reed-Solomon `(k, n)`.
    pub fn fec(&self) -> (u8, u8) {
        (self.fec_k, self.fec_n)
    }

    /// The share of a block the rung can lose and still rebuild, percent.
    pub fn parity_percent(&self) -> f64 {
        f64::from(self.fec_n.saturating_sub(self.fec_k)) / f64::from(self.fec_n) * 100.0
    }
}

/// The default ladder. Rung 0 is the high-quality default the controller climbs
/// back to; the last rung is the rescue rung (200% FEC) for a very degraded
/// link.
pub const DEFAULT_TIERS: [BitrateTier; 4] = [
    BitrateTier {
        name: "high",
        bitrate_kbps: 4000,
        fec_k: 8,
        fec_n: 12,
    },
    BitrateTier {
        name: "medium",
        bitrate_kbps: 3000,
        fec_k: 8,
        fec_n: 14,
    },
    BitrateTier {
        name: "low",
        bitrate_kbps: 2000,
        fec_k: 8,
        fec_n: 16,
    },
    BitrateTier {
        name: "rescue",
        bitrate_kbps: 1200,
        fec_k: 4,
        fec_n: 12,
    },
];

/// One receiver-measured sample of the downlink.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkSample {
    /// Payloads that never arrived, percent of those due.
    pub loss_percent: f64,
    pub rssi_dbm: f64,
    /// Payloads FEC had to rebuild, percent of those due; `None` when the
    /// receiver does not report it.
    pub recovered_percent: Option<f64>,
}

/// The action a single hysteresis tick decides on, given the current rung.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierAction {
    /// Hold the current rung.
    Hold,
    /// Move down one rung (toward the rescue rung) — the link is degrading.
    StepDown,
    /// Move up one rung (toward the high rung) — the link has recovered.
    StepUp,
}

/// The hysteresis state that survives across ticks. Separated from the I/O so it
/// is pure + unit-testable: the streaks, the cooldown instants, and the current
/// rung index. `decide` is the whole decision; the run loop only does I/O.
#[derive(Debug, Clone)]
pub struct Hysteresis {
    tiers: Vec<BitrateTier>,
    current_tier_idx: usize,
    bad_streak: u32,
    clean_streak: u32,
    last_down_at: Option<Instant>,
    last_up_at: Option<Instant>,
    last_action_reason: String,
}

impl Hysteresis {
    /// Fresh state on rung `starting_tier_idx` of `tiers`, which must not be
    /// empty.
    pub fn new(tiers: &[BitrateTier], starting_tier_idx: usize) -> Self {
        assert!(!tiers.is_empty(), "tier ladder must have at least one rung");
        Self {
            tiers: tiers.to_vec(),
            current_tier_idx: starting_tier_idx.min(tiers.len() - 1),
            bad_streak: 0,
            clean_streak: 0,
            last_down_at: None,
            last_up_at: None,
            last_action_reason: "initial".to_string(),
        }
    }

    /// The rung the ladder is currently on.
    pub fn current_tier_idx(&self) -> usize {
        self.current_tier_idx
    }

    /// The current rung's settings.
    pub fn tier(&self) -> BitrateTier {
        self.tiers[self.current_tier_idx]
    }

    pub fn bad_streak(&self) -> u32 {
        self.bad_streak
    }

    pub fn clean_streak(&self) -> u32 {
        self.clean_streak
    }

    pub fn last_action_reason(&self) -> &str {
        &self.last_action_reason
    }

    /// Fold one tick into the hysteresis state and return the action to take.
    /// `now` is supplied so the cooldowns are testable without sleeping.
    ///
    /// `sample` is what the receiver measured, `None` when no usable report
    /// arrived. `backpressured` is the local transmit queue: more is being
    /// offered than the air carries, which the receiver cannot see because the
    /// excess never gets a sequence number.
    ///
    /// * **Bad**: the queue is backed up, or the receiver measured loss, a weak
    ///   signal, or FEC rebuilding more than [`STEP_DOWN_STRAIN_SHARE`] of what
    ///   the rung's parity can carry. The last one trips while the picture is
    ///   still whole. Enough bad ticks in a row step down one rung.
    /// * **Clean**: a receiver sample well inside every limit. Only these step
    ///   up: a clear transmit queue says nothing about reception.
    /// * **No report and a clear queue**: the rung holds. The link may be worse
    ///   than it was when the last report arrived, so nothing counts as clean.
    /// * Anything else decays both streaks by one and holds.
    pub fn decide(
        &mut self,
        sample: Option<LinkSample>,
        backpressured: bool,
        now: Instant,
    ) -> TierAction {
        if let Some(reason) = self.bad_reason(sample, backpressured) {
            return self.bad_tick(reason, now);
        }
        match sample {
            Some(s) if self.is_clean(&s) => self.clean_tick(&s, now),
            Some(_) => {
                self.bad_streak = self.bad_streak.saturating_sub(1);
                self.clean_streak = self.clean_streak.saturating_sub(1);
                TierAction::Hold
            }
            None => {
                self.bad_streak = self.bad_streak.saturating_sub(1);
                self.clean_streak = 0;
                TierAction::Hold
            }
        }
    }

    /// Why this tick counts against the rung, or `None` when it does not.
    fn bad_reason(&self, sample: Option<LinkSample>, backpressured: bool) -> Option<String> {
        if let Some(s) = sample {
            if s.loss_percent > STEP_DOWN_LOSS_PCT || s.rssi_dbm < STEP_DOWN_RSSI_DBM {
                return Some(format!("loss={:.1}_rssi={:.0}", s.loss_percent, s.rssi_dbm));
            }
        }
        if backpressured {
            return Some("tx_queue_congested".to_string());
        }
        let recovered = sample?.recovered_percent?;
        (recovered >= self.tier().parity_percent() * STEP_DOWN_STRAIN_SHARE)
            .then(|| format!("fec_recovered={recovered:.1}"))
    }

    /// Whether `s` is good enough to climb on: clear of every step-down limit
    /// with room to spare, the next rung up's parity included, so a step up is
    /// not undone by the FEC strain it brings.
    fn is_clean(&self, s: &LinkSample) -> bool {
        let target = &self.tiers[self.current_tier_idx.saturating_sub(1)];
        s.loss_percent < STEP_UP_LOSS_PCT
            && s.rssi_dbm > STEP_UP_RSSI_DBM
            && s.recovered_percent
                .is_none_or(|r| r < target.parity_percent() * STEP_UP_STRAIN_SHARE)
    }

    fn bad_tick(&mut self, reason: String, now: Instant) -> TierAction {
        self.bad_streak += 1;
        self.clean_streak = 0;
        let cooldown_ok = self
            .last_down_at
            .is_none_or(|t| now.duration_since(t) >= STEP_DOWN_COOLDOWN);
        if self.bad_streak < STEP_DOWN_REQUIRED_BAD_SAMPLES
            || self.current_tier_idx + 1 >= self.tiers.len()
            || !cooldown_ok
        {
            return TierAction::Hold;
        }
        self.current_tier_idx += 1;
        self.last_down_at = Some(now);
        self.bad_streak = 0;
        self.last_action_reason = reason;
        TierAction::StepDown
    }

    fn clean_tick(&mut self, s: &LinkSample, now: Instant) -> TierAction {
        self.clean_streak += 1;
        self.bad_streak = 0;
        let cooldown_ok = self
            .last_up_at
            .is_none_or(|t| now.duration_since(t) >= STEP_UP_COOLDOWN);
        if self.clean_streak < STEP_UP_REQUIRED_CLEAN_SAMPLES
            || self.current_tier_idx == 0
            || !cooldown_ok
        {
            return TierAction::Hold;
        }
        self.current_tier_idx -= 1;
        self.last_up_at = Some(now);
        self.clean_streak = 0;
        self.last_action_reason =
            format!("clean_loss={:.1}_rssi={:.0}", s.loss_percent, s.rssi_dbm);
        TierAction::StepUp
    }
}

#[cfg(test)]
mod tests;
