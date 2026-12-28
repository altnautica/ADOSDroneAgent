//! SNR-tracking MCS ladder.
//!
//! The data plane shipped with a **static** MCS 1 — QPSK 1/2, 13.0 Mbps PHY,
//! ~5 dB required SNR. That is the second-lowest rung of eight: maximum
//! sensitivity, minimum throughput, held against a bench-measured **35 dB**.
//! One full (`main`) video stream at MCS 1 costs 48% airtime, so a static rung is what
//! makes a 24-drone fleet not fit on one channel.
//!
//! This module is the pure decision half: given a measured SNR it picks the
//! highest rung whose required SNR is met with margin, and gates the move behind
//! an asymmetric streak. The I/O half (issuing `set_radio` over the `wfb_tx`
//! management socket, with a respawn fallback) lives in [`crate::process`], and
//! the 1 Hz sampling loop that drives it is [`crate::bitrate::BitrateController`].
//!
//! The rung table is [`ados_link_model::mcs`].
//!
//! # Hysteresis
//!
//! Deliberately asymmetric, because the two directions are not symmetric risks:
//! losing range is instant and dangerous, gaining it is not urgent.
//!
//! - **Down** after [`MCS_STEP_DOWN_REQUIRED_BAD_SAMPLES`] (2) consecutive
//!   samples whose SNR no longer supports the live rung, and it drops **straight
//!   to the supported rung** rather than one step at a time — an intermediate
//!   rung the SNR does not support is not a safe place to spend 5 s.
//! - **Up** only after `bitrate::STEP_UP_REQUIRED_CLEAN_SAMPLES` (30)
//!   consecutive samples supporting a higher rung, and then by exactly **one**
//!   rung, so a climb probes each rung for 30 s instead of leaping.
//! - Cooldowns are the tier ladder's own (`bitrate::STEP_DOWN_COOLDOWN` 5 s /
//!   `bitrate::STEP_UP_COOLDOWN` 30 s).
//! - A sample that supports exactly the live rung decays both streaks, so a
//!   marginal period straddling a threshold triggers nothing.

use std::time::Instant;

use ados_link_model::hop::caps::LinkPhy;
use ados_link_model::mcs::{clamp_cap, target_mcs_on, MCS_FLOOR};

use crate::bitrate::{STEP_DOWN_COOLDOWN, STEP_UP_COOLDOWN, STEP_UP_REQUIRED_CLEAN_SAMPLES};

/// Consecutive SNR samples below the live rung's threshold before stepping down.
/// Two, against thirty for the climb — see the module hysteresis note.
pub const MCS_STEP_DOWN_REQUIRED_BAD_SAMPLES: u32 = 2;

/// Consecutive controller ticks with no usable link sample before the ladder
/// falls back to [`MCS_FLOOR`]. A sample already counts as unusable once the
/// peer report is stale, so this only absorbs a single missed tick.
pub const NO_SAMPLE_FLOOR_TICKS: u32 = 2;

/// The SNR ladder's cross-tick state: the live rung, the two streaks, and the
/// per-direction cooldown instants. Pure — `decide` is the whole decision and
/// `now` is injected, so the asymmetry is testable without sleeping.
#[derive(Debug, Clone)]
pub struct McsLadder {
    cap: u8,
    current: u8,
    bad_streak: u32,
    good_streak: u32,
    last_down_at: Option<Instant>,
    last_up_at: Option<Instant>,
    last_reason: String,
    /// Consecutive ticks with no usable link sample. Reset by any real sample.
    no_sample_streak: u32,
    /// The data-plane PHY the thresholds are read for.
    phy: LinkPhy,
}

impl McsLadder {
    /// Ladder capped at `cap`, believing the transmitter is on `starting_mcs`.
    ///
    /// `starting_mcs` is recorded as-is, NOT clamped into the cap: it is what
    /// `wfb_tx` was spawned with, and pretending otherwise would make the first
    /// snapshot lie. A start above the cap simply reads as an unsupported rung
    /// and is stepped down on the next two samples.
    pub fn new(cap: u8, starting_mcs: u8) -> Self {
        Self {
            cap: clamp_cap(cap),
            current: starting_mcs,
            bad_streak: 0,
            good_streak: 0,
            last_down_at: None,
            last_up_at: None,
            last_reason: "initial".to_string(),
            no_sample_streak: 0,
            phy: LinkPhy::BASELINE,
        }
    }

    /// Read thresholds for the data plane's width and coding.
    pub fn set_phy(&mut self, phy: LinkPhy) {
        self.phy = phy;
    }

    pub fn phy(&self) -> LinkPhy {
        self.phy
    }

    /// The rung the ladder believes is live.
    pub fn current(&self) -> u8 {
        self.current
    }

    /// The effective cap (already clamped into `MCS_FLOOR..=LADDER_MAX_MCS`).
    pub fn cap(&self) -> u8 {
        self.cap
    }

    pub fn bad_streak(&self) -> u32 {
        self.bad_streak
    }

    pub fn good_streak(&self) -> u32 {
        self.good_streak
    }

    pub fn last_reason(&self) -> &str {
        &self.last_reason
    }

    /// Re-sync the believed rung to what the transmitter actually reports.
    ///
    /// `set_radio` can be silently ignored by the driver, and a whole-group
    /// respawn re-keys the data plane from the retained tunables. Either way the
    /// ladder must track reality, not its own intent, or every later decision is
    /// computed against a rung that is not on the air.
    pub fn observe(&mut self, live_mcs: u8) {
        if live_mcs != self.current {
            self.current = live_mcs;
        }
    }

    /// Fold one SNR sample in and return the rung to apply, or `None` to hold.
    ///
    /// A sample below the live rung's threshold grows the bad streak; two of them
    /// (past the step-down cooldown) drop straight to the supported rung. A
    /// sample supporting a higher rung grows the good streak; thirty of them
    /// (past the step-up cooldown) climb exactly one rung. A sample supporting
    /// exactly the live rung decays both streaks and holds.
    pub fn decide(&mut self, snr_db: f64, now: Instant) -> Option<u8> {
        self.no_sample_streak = 0;
        let target = target_mcs_on(snr_db, self.cap, &self.phy);

        if target < self.current {
            self.bad_streak += 1;
            self.good_streak = 0;
            let cooldown_ok = self
                .last_down_at
                .is_none_or(|t| now.duration_since(t) >= STEP_DOWN_COOLDOWN);
            if self.bad_streak >= MCS_STEP_DOWN_REQUIRED_BAD_SAMPLES && cooldown_ok {
                let from = self.current;
                self.current = target;
                self.last_down_at = Some(now);
                self.bad_streak = 0;
                self.last_reason = format!("snr={snr_db:.0}_down_{from}_to_{target}");
                return Some(target);
            }
            return None;
        }

        if target > self.current {
            self.good_streak += 1;
            self.bad_streak = 0;
            let cooldown_ok = self
                .last_up_at
                .is_none_or(|t| now.duration_since(t) >= STEP_UP_COOLDOWN);
            if self.good_streak >= STEP_UP_REQUIRED_CLEAN_SAMPLES && cooldown_ok {
                let from = self.current;
                // One rung per climb, never past the SNR-supported target.
                self.current = (self.current + 1).min(target);
                self.last_up_at = Some(now);
                self.good_streak = 0;
                self.last_reason = format!("snr={snr_db:.0}_up_{from}_to_{}", self.current);
                return Some(self.current);
            }
            return None;
        }

        self.bad_streak = self.bad_streak.saturating_sub(1);
        self.good_streak = self.good_streak.saturating_sub(1);
        None
    }

    /// Fold one tick that had no usable link sample and return the rung to
    /// apply, or `None` to hold.
    ///
    /// Link feedback most often stops because the link got worse, and a peer
    /// that decodes nothing reports exactly that. Holding a high rung then keeps
    /// the downlink dead at range, so after [`NO_SAMPLE_FLOOR_TICKS`] such ticks
    /// in a row the ladder drops straight to [`MCS_FLOOR`], ignoring the
    /// step-down cooldown. It stays there until real samples earn a climb.
    pub fn decide_no_sample(&mut self, now: Instant) -> Option<u8> {
        self.no_sample_streak = self.no_sample_streak.saturating_add(1);
        self.bad_streak = 0;
        self.good_streak = 0;
        if self.no_sample_streak < NO_SAMPLE_FLOOR_TICKS || self.current <= MCS_FLOOR {
            return None;
        }
        let from = self.current;
        self.current = MCS_FLOOR;
        self.last_down_at = Some(now);
        self.last_reason = format!("no_sample_down_{from}_to_{MCS_FLOOR}");
        Some(MCS_FLOOR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_link_model::mcs::LADDER_MAX_MCS;
    use std::time::Duration;

    /// Step DOWN takes exactly two consecutive bad samples: the first must hold.
    #[test]
    fn step_down_requires_two_consecutive_bad_samples() {
        let mut l = McsLadder::new(5, 5);
        let t0 = Instant::now();
        // 10 dB supports only MCS 1 while the ladder sits on 5.
        assert_eq!(l.decide(10.0, t0), None, "first bad sample must hold");
        assert_eq!(l.bad_streak(), 1);
        assert_eq!(l.decide(10.0, t0), Some(1), "second bad sample must act");
        assert_eq!(l.current(), 1);
    }

    /// A good sample between two bad ones resets the bad streak, so a single
    /// dropout cannot accumulate into a step-down across minutes.
    #[test]
    fn interleaved_good_sample_resets_the_bad_streak() {
        let mut l = McsLadder::new(5, 3);
        let t0 = Instant::now();
        assert_eq!(l.decide(10.0, t0), None); // bad: 10 dB < MCS 3's 21
        assert_eq!(l.bad_streak(), 1);
        assert_eq!(l.decide(35.0, t0), None); // good: supports 5 > 3
        assert_eq!(l.bad_streak(), 0);
        assert_eq!(l.decide(10.0, t0), None, "streak restarted, must hold");
        assert_eq!(l.current(), 3);
    }

    /// An on-rung sample decays the bad streak rather than freezing it, so a
    /// marginal period straddling a threshold triggers nothing.
    #[test]
    fn on_rung_sample_decays_both_streaks() {
        let mut l = McsLadder::new(3, 3);
        let t0 = Instant::now();
        assert_eq!(l.decide(10.0, t0), None);
        assert_eq!(l.bad_streak(), 1);
        // 21 dB supports exactly MCS 3, the live rung: neither bad nor good.
        assert_eq!(l.decide(21.0, t0), None);
        assert_eq!(l.bad_streak(), 0);
        assert_eq!(l.good_streak(), 0);
        assert_eq!(l.current(), 3);
    }

    /// A collapse drops straight to the supported rung, not one step at a time:
    /// an intermediate rung the SNR does not support is not a safe place to sit.
    #[test]
    fn step_down_lands_on_the_supported_rung_in_one_move() {
        let mut l = McsLadder::new(5, 5);
        let t0 = Instant::now();
        l.decide(10.0, t0);
        assert_eq!(l.decide(10.0, t0), Some(1));
        assert_eq!(l.current(), 1);
    }

    /// Step UP takes thirty consecutive good samples — sample 29 must hold.
    #[test]
    fn step_up_requires_thirty_consecutive_good_samples() {
        let mut l = McsLadder::new(5, 1);
        let t0 = Instant::now();
        for i in 1..STEP_UP_REQUIRED_CLEAN_SAMPLES {
            assert_eq!(l.decide(35.0, t0), None, "sample {i} must hold");
            assert_eq!(l.good_streak(), i);
        }
        assert_eq!(
            l.decide(35.0, t0),
            Some(2),
            "sample {STEP_UP_REQUIRED_CLEAN_SAMPLES} must act"
        );
        assert_eq!(l.current(), 2);
    }

    /// A climb probes one rung at a time even with 35 dB of headroom, and each
    /// step needs its own thirty samples plus the 30 s cooldown.
    #[test]
    fn climb_is_one_rung_per_thirty_samples_and_stops_at_the_cap() {
        let mut l = McsLadder::new(3, 1);
        let mut now = Instant::now();
        let mut reached = Vec::new();
        // Six full 30-sample windows: enough for 1->2->3 with three to spare.
        for _ in 0..6 {
            for _ in 0..STEP_UP_REQUIRED_CLEAN_SAMPLES {
                if let Some(m) = l.decide(35.0, now) {
                    reached.push(m);
                }
            }
            now += STEP_UP_COOLDOWN;
        }
        assert_eq!(reached, vec![2, 3], "one rung per window, then capped");
        assert_eq!(l.current(), 3);
    }

    /// The acceptance invariant: no sequence of samples, however clean, pushes
    /// the ladder past its configured cap — nor past the hard ceiling.
    #[test]
    fn ladder_never_exceeds_the_configured_cap() {
        for cap in [1u8, 2, 3, 4, 5, 7] {
            let mut l = McsLadder::new(cap, MCS_FLOOR);
            let mut now = Instant::now();
            for _ in 0..40 {
                for _ in 0..STEP_UP_REQUIRED_CLEAN_SAMPLES {
                    l.decide(f64::INFINITY, now);
                    assert!(
                        l.current() <= clamp_cap(cap),
                        "cap {cap} breached: {}",
                        l.current()
                    );
                    assert!(l.current() <= LADDER_MAX_MCS);
                }
                now += STEP_UP_COOLDOWN;
            }
            assert_eq!(l.current(), clamp_cap(cap), "cap {cap} not reached");
        }
    }

    /// A start above the cap is honest (not silently clamped) and is corrected
    /// downward by the normal two-bad-sample path.
    #[test]
    fn start_above_the_cap_is_reported_then_stepped_down() {
        let mut l = McsLadder::new(3, 5);
        assert_eq!(l.current(), 5, "must report the rung wfb_tx was spawned on");
        assert_eq!(l.cap(), 3);
        let t0 = Instant::now();
        // 35 dB supports MCS 5, but the cap makes the target 3 → a bad sample.
        assert_eq!(l.decide(35.0, t0), None);
        assert_eq!(l.decide(35.0, t0), Some(3));
        assert_eq!(l.current(), 3);
    }

    /// The step-down cooldown gates a second consecutive drop, so a flapping
    /// link cannot walk the ladder down faster than 5 s per step.
    #[test]
    fn step_down_cooldown_gates_a_second_drop() {
        let mut l = McsLadder::new(5, 5);
        let t0 = Instant::now();
        l.decide(22.0, t0); // supports 3, live 5 → bad
        assert_eq!(l.decide(22.0, t0), Some(3));
        // Still bad, but inside the 5 s cooldown: no further move.
        l.decide(10.0, t0);
        assert_eq!(l.decide(10.0, t0), None);
        assert_eq!(l.current(), 3);
        // Past the cooldown the very next sample drops: the bad streak already
        // sits past the required count from the blocked window, so the cooldown
        // was the only thing holding it — the same carry-over the tier ladder has.
        let later = t0 + STEP_DOWN_COOLDOWN + Duration::from_millis(1);
        assert_eq!(l.decide(10.0, later), Some(1));
        assert_eq!(l.current(), 1);
    }

    /// `observe` re-syncs to reality: after a respawn or a driver that ignored
    /// the request, later decisions are computed against the live rung.
    #[test]
    fn observe_resyncs_to_the_live_rung() {
        let mut l = McsLadder::new(5, 5);
        l.observe(1);
        assert_eq!(l.current(), 1);
        let t0 = Instant::now();
        // Now on rung 1 with 35 dB, this is a CLIMB, not a hold.
        assert_eq!(l.decide(35.0, t0), None);
        assert_eq!(l.good_streak(), 1);
    }

    /// A cap of 1 pins the ladder: no climb is ever possible, which is how an
    /// operator disables the rate half while leaving FEC adaptation armed.
    #[test]
    fn cap_of_one_pins_the_ladder_to_the_floor() {
        let mut l = McsLadder::new(1, 1);
        let mut now = Instant::now();
        for _ in 0..10 {
            for _ in 0..STEP_UP_REQUIRED_CLEAN_SAMPLES {
                assert_eq!(l.decide(35.0, now), None);
            }
            now += STEP_UP_COOLDOWN;
        }
        assert_eq!(l.current(), 1);
    }

    /// A climbed ladder whose link feedback goes stale falls to the floor rather
    /// than holding the high rung the link can no longer carry, and stays there
    /// until real samples earn a climb.
    #[test]
    fn losing_every_link_sample_drops_the_ladder_to_the_floor() {
        let t0 = Instant::now();
        let mut l = McsLadder::new(3, 3);
        // The step-down cooldown is running from a recent drop; the fail-safe
        // does not wait for it.
        l.last_down_at = Some(t0);
        for _ in 1..NO_SAMPLE_FLOOR_TICKS {
            assert_eq!(l.decide_no_sample(t0), None);
        }
        assert_eq!(l.decide_no_sample(t0), Some(MCS_FLOOR));
        assert_eq!(l.current(), MCS_FLOOR);
        assert_eq!(l.decide_no_sample(t0), None, "already on the floor");
        // A fresh strong sample starts the climb from the floor, one rung at a time.
        let mut now = t0 + STEP_UP_COOLDOWN;
        for _ in 1..STEP_UP_REQUIRED_CLEAN_SAMPLES {
            assert_eq!(l.decide(35.0, now), None);
        }
        now += Duration::from_millis(1);
        assert_eq!(l.decide(35.0, now), Some(2));
    }

    /// One missed tick between real samples does not reset a healthy rung.
    #[test]
    fn a_single_missed_sample_holds_the_rung() {
        let t0 = Instant::now();
        let mut l = McsLadder::new(3, 3);
        assert_eq!(l.decide_no_sample(t0), None);
        assert_eq!(l.decide(22.0, t0), None);
        assert_eq!(l.decide_no_sample(t0), None);
        assert_eq!(l.current(), 3);
    }

    /// The rung thresholds move with the link: 40 MHz needs 3 dB more.
    #[test]
    fn the_ladder_reads_thresholds_for_its_phy() {
        let t0 = Instant::now();
        let mut l = McsLadder::new(LADDER_MAX_MCS, 3);
        l.set_phy(LinkPhy {
            width_mhz: 40,
            ldpc: false,
            stbc: false,
        });
        assert_eq!(l.decide(22.0, t0), None);
        assert_eq!(l.decide(22.0, t0 + STEP_DOWN_COOLDOWN), Some(2));
    }
}
