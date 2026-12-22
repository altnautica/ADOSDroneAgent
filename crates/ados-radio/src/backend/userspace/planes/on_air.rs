//! What the radio really sent of the frames handed to its driver daemon. The
//! daemon connection accepts frames whether or not they ever leave the
//! antenna, so a plane reports bytes as injected only as far as the adapter's
//! own transmit counter moved.

use std::time::Duration;

use ados_radio_wire::{Msg, StatsMsg};

use super::RadiodClient;

/// How long the daemon gets to answer for its counters.
const STATS_TIMEOUT: Duration = Duration::from_secs(1);

/// The adapter's counters, or `None` when the daemon did not answer in time.
pub(crate) async fn radio_stats(client: &RadiodClient, adapter: u32) -> Option<StatsMsg> {
    match tokio::time::timeout(STATS_TIMEOUT, client.request(Msg::GetStats { id: adapter })).await {
        Ok(Ok(Msg::Stats(s))) => Some(s),
        other => {
            tracing::debug!(adapter, answer = ?other, "radio.userspace.stats_unanswered");
            None
        }
    }
}

/// One interval of the adapter's transmitter against what was queued for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OnAir {
    /// Frames handed to the daemon.
    queued: u64,
    /// Frames the adapter sent, at most `queued` (other connections may share
    /// the adapter).
    sent: u64,
    /// Frames the adapter failed to send or dropped.
    pub errors: u64,
}

/// Compare two reads of the adapter's counters. Without an earlier read
/// nothing is proven sent.
pub(crate) fn on_air(prev: Option<&StatsMsg>, now: &StatsMsg, queued: u64) -> OnAir {
    let (sent, errors) = prev.map_or((0, 0), |p| {
        (
            grown(p.tx_frames, now.tx_frames),
            grown(p.tx_err, now.tx_err),
        )
    });
    OnAir {
        queued,
        sent: sent.min(queued),
        errors,
    }
}

/// Growth of a counter; one that went backwards restarted from zero.
fn grown(prev: u64, now: u64) -> u64 {
    now.checked_sub(prev).unwrap_or(now)
}

impl OnAir {
    /// The part of `amount` (bytes or frames of the queued ones) that went on
    /// air. Rounded up, so only a silent transmitter reads zero.
    pub(crate) fn share(&self, amount: u64) -> u64 {
        if self.queued == 0 {
            return 0;
        }
        let part = u128::from(amount) * u128::from(self.sent);
        part.div_ceil(u128::from(self.queued)) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counters(tx_frames: u64, tx_err: u64) -> StatsMsg {
        StatsMsg {
            tx_frames,
            tx_err,
            ..StatsMsg::default()
        }
    }

    #[test]
    fn injected_bytes_follow_the_adapters_own_counter() {
        let prev = counters(1000, 5);
        let share = |sent: u64| on_air(Some(&prev), &counters(1000 + sent, 5), 10).share(4000);
        assert_eq!(share(0), 0, "a frozen transmitter injects nothing");
        assert_eq!(share(5), 2000);
        assert_eq!(share(10), 4000);
        assert_eq!(share(500), 4000, "other senders' frames are not ours");
        // A small plane beside a busy one still shows progress.
        assert_eq!(
            on_air(Some(&prev), &counters(1001, 5), 1000).share(100),
            1,
            "only a silent transmitter reads zero"
        );
        assert_eq!(on_air(Some(&prev), &counters(1010, 5), 0).share(4000), 0);
    }

    #[test]
    fn counters_that_go_backwards_restarted_from_zero() {
        let air = on_air(Some(&counters(1000, 50)), &counters(4, 2), 8);
        assert_eq!((air.share(8), air.errors), (4, 2));
    }

    #[test]
    fn the_first_read_is_only_a_baseline() {
        let air = on_air(None, &counters(1000, 50), 8);
        assert_eq!((air.share(8), air.errors), (0, 0));
    }
}
