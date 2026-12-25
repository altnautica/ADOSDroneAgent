//! Inbound-stall detection for the ground mediamtx.
//!
//! mediamtx's `bytesReceived` on path `main` is the proof that radio video is
//! reaching the media server. It is only expected to grow while the radio
//! delivers the served drone's video, which the ingest counts as it arrives. So
//! a flat counter with nothing delivered is the healthy idle state of a ground
//! station with no drone in range, and only a flat counter for [`STALL_WINDOW`]
//! of continuous delivery means the media server wedged.

use std::time::{Duration, Instant};

/// Poll cadence for the mediamtx path counter and the delivered count.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How long `bytesReceived` may stay flat while video is delivered before
/// mediamtx is restarted.
pub const STALL_WINDOW: Duration = Duration::from_secs(12);

/// What the caller should do after one poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Healthy,
    Restart,
}

/// Stall tracker. Feed it one observation per poll.
#[derive(Debug, Default)]
pub struct StallWatchdog {
    last_bytes: Option<u64>,
    last_delivered: u64,
    /// When the counter last grew, or a poll last found nothing delivered (the
    /// window starts only once video arrives).
    last_progress: Option<Instant>,
}

impl StallWatchdog {
    pub fn new() -> Self {
        Self::default()
    }

    /// `bytes` is the path counter (`None` when the API did not answer);
    /// `delivered` is the running total of packets the radio handed over.
    pub fn observe(&mut self, bytes: Option<u64>, delivered: u64, now: Instant) -> Verdict {
        let delivering = delivered != self.last_delivered;
        self.last_delivered = delivered;
        let grew = match (self.last_bytes, bytes) {
            (Some(prev), Some(cur)) => cur != prev,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        if bytes.is_some() {
            self.last_bytes = bytes;
        }
        if grew || !delivering {
            self.last_progress = Some(now);
            return Verdict::Healthy;
        }
        let since = *self.last_progress.get_or_insert(now);
        if now.duration_since(since) >= STALL_WINDOW {
            Verdict::Restart
        } else {
            Verdict::Healthy
        }
    }
}

#[cfg(test)]
mod tests;
