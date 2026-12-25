//! The size of the video queue in front of the data-plane transmitter.
//!
//! `wfb_tx` reads video off its UDP 5600 socket, so the socket's receive buffer
//! is a queue. Left at the host default (megabytes) it holds seconds of stale
//! video on a busy channel before anything drops. It is sized in time instead:
//! [`VIDEO_QUEUE_MS`] at the encoder's rate.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use ados_link_model::tiers::DEFAULT_TIERS;

/// How much video may wait in front of the transmitter.
pub const VIDEO_QUEUE_MS: u32 = 300;

/// Bytes of `kbps` video in [`VIDEO_QUEUE_MS`].
fn queue_bytes(kbps: u32) -> u32 {
    kbps.saturating_mul(VIDEO_QUEUE_MS) / 8
}

/// The encoder rate the queue is sized for, shared by the bitrate controller
/// (which sets it), the transmitter spawn and the receive-queue watchdog.
#[derive(Debug, Clone)]
pub struct VideoQueue(Arc<AtomicU32>);

impl Default for VideoQueue {
    fn default() -> Self {
        Self(Arc::new(AtomicU32::new(DEFAULT_TIERS[0].bitrate_kbps)))
    }
}

impl VideoQueue {
    /// Follow the encoder's current ceiling (its own rate while nothing clamps
    /// it).
    pub fn set_rate_kbps(&self, kbps: u32) {
        self.0.store(kbps, Ordering::Relaxed);
    }

    /// The `-R` receive buffer for a transmitter started now. The size is fixed
    /// for the life of the process while the ladder may climb, so it never goes
    /// below what the top rung needs: a buffer sized on the rescue rung would
    /// drop every keyframe after the recovery.
    pub fn socket_bytes(&self) -> u32 {
        queue_bytes(self.rate_kbps().max(DEFAULT_TIERS[0].bitrate_kbps))
    }

    /// The queue depth, as `/proc/net/udp` counts it, that means more is offered
    /// than the air carries. The kernel doubles the requested buffer and charges
    /// each datagram its bookkeeping, so at the top rung this is half of a full
    /// buffer: it trips before the socket drops.
    pub fn backlog_bytes(&self) -> u64 {
        u64::from(queue_bytes(self.rate_kbps()))
    }

    fn rate_kbps(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_queue_holds_300_ms_at_the_current_rate() {
        let q = VideoQueue::default();
        assert_eq!((q.socket_bytes(), q.backlog_bytes()), (150_000, 150_000));
        q.set_rate_kbps(1200);
        assert_eq!(q.backlog_bytes(), 45_000);
        assert_eq!(
            q.socket_bytes(),
            150_000,
            "a socket opened on the rescue rung still fits the top rung"
        );
        q.set_rate_kbps(8000);
        assert_eq!((q.socket_bytes(), q.backlog_bytes()), (300_000, 300_000));
    }
}
