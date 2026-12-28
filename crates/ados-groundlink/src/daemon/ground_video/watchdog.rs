//! Tells when the ground mediamtx is alive but no longer works.
//!
//! One that stopped answering its control API is wedged whatever the radio
//! does: with every drone on the hotspot nothing else would show it. It gets
//! [`SILENT_WINDOW`] from the first poll it left unanswered, and
//! [`START_WINDOW`] while it has not answered at all yet.
//!
//! One that answers can still have stopped taking radio video in. mediamtx's `bytesReceived` over the radio's paths (`dNN-rtl`) is the proof
//! that radio video is reaching the media server. It is only expected to grow
//! while the radio delivers some drone's video, which the ingests count as it
//! arrives. So a flat counter with nothing delivered is the healthy idle state
//! of a ground station with no drone in range, and only a flat counter for
//! [`STALL_WINDOW`] of continuous delivery means the media server wedged.
//!
//! The pulled paths take no part in that. Their bytes come over the hotspot, so
//! one that stops says that a drone left and one that runs says nothing about the
//! radio. mediamtx itself ends a pull that brings nothing for its read timeout
//! and dials again every few seconds for as long as the path exists.

use std::time::{Duration, Instant};

/// Poll cadence for the mediamtx path counters and the delivered count.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How long `bytesReceived` may stay flat while video is delivered before
/// mediamtx is restarted.
pub const STALL_WINDOW: Duration = Duration::from_secs(12);

/// How long the control API may leave every poll unanswered before mediamtx is
/// restarted.
pub const SILENT_WINDOW: Duration = Duration::from_secs(12);

/// [`SILENT_WINDOW`] for a mediamtx that has not answered since it was started:
/// on a loaded board the first answer can take far longer than any later one,
/// and a restart would only make it begin again.
pub const START_WINDOW: Duration = Duration::from_secs(60);

/// What one poll says about mediamtx. Anything but healthy calls for a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Healthy,
    /// The control API does not answer.
    Silent,
    /// Radio video is delivered and none of it is taken in.
    Stalled,
}

/// The state of one mediamtx, from its start on. Feed it one observation per
/// poll.
#[derive(Debug, Default)]
pub struct StallWatchdog {
    /// The first of the polls in a row that got no answer.
    silent_since: Option<Instant>,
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

    /// `bytes` is the sum of the path counters (`None` when the API did not answer);
    /// `delivered` is the running total of packets the radio handed over.
    pub fn observe(&mut self, bytes: Option<u64>, delivered: u64, now: Instant) -> Verdict {
        let delivering = delivered != self.last_delivered;
        self.last_delivered = delivered;
        if !delivering {
            self.last_progress = Some(now);
        }
        let Some(bytes) = bytes else {
            let window = match self.last_bytes {
                Some(_) => SILENT_WINDOW,
                None => START_WINDOW,
            };
            let since = *self.silent_since.get_or_insert(now);
            return if now.duration_since(since) >= window {
                Verdict::Silent
            } else {
                Verdict::Healthy
            };
        };
        self.silent_since = None;
        if self.last_bytes.replace(bytes) != Some(bytes) {
            self.last_progress = Some(now);
        }
        let since = *self.last_progress.get_or_insert(now);
        if now.duration_since(since) >= STALL_WINDOW {
            Verdict::Stalled
        } else {
            Verdict::Healthy
        }
    }
}

#[cfg(test)]
mod tests;
