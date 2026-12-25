//! The router's own commands the flight controller never acknowledged.
//!
//! Stream-rate requests, the banner request and mode changes go out as
//! `COMMAND_LONG`, which a flight controller answers with a `COMMAND_ACK`
//! naming the command. One that stays unanswered was lost on the way there or
//! back, so the count is evidence of a lossy link that nothing else shows. An
//! ACK to a client's command of the same kind is indistinguishable (this
//! dialect build carries no ACK target), so the count can only be too low.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::connection::locked;

/// How long an ACK may take before it counts as missing.
pub(crate) const ACK_TIMEOUT: Duration = Duration::from_secs(3);

/// The commands awaiting an ACK, oldest first, and how many never got one.
#[derive(Debug, Default)]
pub(crate) struct OwnAcks {
    pending: Mutex<VecDeque<(u16, Instant)>>,
    missing: AtomicU64,
}

impl OwnAcks {
    /// `command` is about to be written at `now`. Recorded before the write, so
    /// an ACK can never arrive ahead of it.
    pub(crate) fn sent(&self, command: u16, now: Instant) {
        locked(&self.pending).push_back((command, now));
    }

    /// The write [`Self::sent`] announced did not reach the flight controller.
    pub(crate) fn unsent(&self, command: u16) {
        let mut p = locked(&self.pending);
        if let Some(at) = p.iter().rposition(|&(c, _)| c == command) {
            p.remove(at);
        }
    }

    /// The flight controller acknowledged `command`.
    pub(crate) fn acked(&self, command: u16) {
        let mut p = locked(&self.pending);
        if let Some(at) = p.iter().position(|&(c, _)| c == command) {
            p.remove(at);
        }
    }

    /// Count the commands unanswered for [`ACK_TIMEOUT`] at `now`.
    pub(crate) fn expire(&self, now: Instant) {
        let mut p = locked(&self.pending);
        let before = p.len();
        p.retain(|&(_, at)| now.saturating_duration_since(at) < ACK_TIMEOUT);
        let lost = before - p.len();
        if lost > 0 {
            self.missing.fetch_add(lost as u64, Ordering::Relaxed);
            tracing::debug!(lost, "fc_command_acks_missing");
        }
    }

    /// The link dropped: nothing on it will be answered, and that says nothing
    /// about its quality.
    pub(crate) fn end_link(&self) {
        locked(&self.pending).clear();
    }

    /// Commands never acknowledged since the process started.
    pub(crate) fn missing(&self) -> u64 {
        self.missing.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unanswered_command_counts_and_only_once() {
        let acks = OwnAcks::default();
        let t0 = Instant::now();
        for command in [511, 511, 42] {
            acks.sent(command, t0);
        }
        acks.acked(511);
        acks.acked(176); // a client's command, none of ours
        acks.expire(t0 + ACK_TIMEOUT - Duration::from_millis(1));
        assert_eq!(acks.missing(), 0, "still inside the window");
        acks.expire(t0 + ACK_TIMEOUT);
        assert_eq!(acks.missing(), 2);
        acks.expire(t0 + ACK_TIMEOUT * 2);
        assert_eq!(acks.missing(), 2);
    }

    #[test]
    fn a_failed_write_and_a_dropped_link_are_not_missing_acks() {
        let acks = OwnAcks::default();
        let t0 = Instant::now();
        acks.sent(511, t0);
        acks.unsent(511);
        acks.sent(176, t0);
        acks.end_link();
        acks.expire(t0 + ACK_TIMEOUT);
        assert_eq!(acks.missing(), 0);
    }
}
