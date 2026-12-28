//! Frame classification and the byte budget that sheds bulk first.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use ados_protocol::mavlink::msg_id;

use super::{
    Priority, RateShaper, ShaperConfig, SharedShaper, CRITICAL_MESSAGE_IDS,
    DEFAULT_BUDGET_BYTES_PER_SEC, DEFAULT_BULK_RESERVE_BYTES, DEFAULT_BURST_BYTES,
};

/// Classify a frame for shedding by its header message id, so a message this
/// build's dialect does not know is still classified. An unreadable header is
/// bulk: an unrecognisable frame is the last thing worth spending a congested
/// lane on.
pub fn frame_priority(frame: &[u8]) -> Priority {
    match msg_id(frame) {
        Some(id) if CRITICAL_MESSAGE_IDS.contains(&id) => Priority::Critical,
        _ => Priority::Bulk,
    }
}

impl Default for ShaperConfig {
    fn default() -> Self {
        Self {
            budget_bytes_per_sec: DEFAULT_BUDGET_BYTES_PER_SEC,
            burst_bytes: DEFAULT_BURST_BYTES,
            bulk_reserve_bytes: DEFAULT_BULK_RESERVE_BYTES,
        }
    }
}

impl RateShaper {
    /// A shaper starting with a full bucket, as of now.
    pub fn new(cfg: ShaperConfig) -> Self {
        Self::starting_at(cfg, Instant::now())
    }

    /// A shaper starting with a full bucket, for every sender on one lane.
    pub fn shared(cfg: ShaperConfig) -> SharedShaper {
        Arc::new(Mutex::new(Self::new(cfg)))
    }

    /// The bounds in force.
    pub fn config(&self) -> ShaperConfig {
        self.cfg
    }

    /// A shaper starting with a full bucket at an explicit instant, so a test
    /// can drive time by hand instead of sleeping.
    pub fn starting_at(cfg: ShaperConfig, now: Instant) -> Self {
        let cfg = ShaperConfig {
            budget_bytes_per_sec: cfg.budget_bytes_per_sec.max(0.0),
            burst_bytes: cfg.burst_bytes.max(0.0),
            // A reserve above the bucket size would starve bulk outright; a
            // negative one would be meaningless. Neither is reachable from the
            // shipped defaults, so this is only defensive.
            bulk_reserve_bytes: cfg.bulk_reserve_bytes.clamp(0.0, cfg.burst_bytes.max(0.0)),
        };
        Self {
            tokens: cfg.burst_bytes,
            cfg,
            last: now,
        }
    }

    /// Tokens currently available.
    pub fn tokens(&self) -> f64 {
        self.tokens
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        if elapsed <= 0.0 {
            return;
        }
        self.last = now;
        self.tokens =
            (self.tokens + elapsed * self.cfg.budget_bytes_per_sec).min(self.cfg.burst_bytes);
    }

    /// Whether a frame of `cost` on-air bytes may be sent now, spending its
    /// tokens if so. A refusal spends nothing.
    pub fn admit(&mut self, now: Instant, cost: usize, priority: Priority) -> bool {
        self.refill(now);
        let floor = match priority {
            Priority::Critical => 0.0,
            Priority::Bulk => self.cfg.bulk_reserve_bytes,
            Priority::Overlay => (self.cfg.bulk_reserve_bytes + self.cfg.burst_bytes) / 2.0,
        };
        let cost = cost as f64;
        if self.tokens - cost >= floor {
            self.tokens -= cost;
            true
        } else {
            false
        }
    }
}

/// [`RateShaper::admit`] on a shared budget, as of now.
pub fn admit(shaper: &SharedShaper, cost: usize, priority: Priority) -> bool {
    shaper
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .admit(Instant::now(), cost, priority)
}
