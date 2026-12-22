//! The mesh share of a shared adapter: frames wait for a window at the end of
//! each cycle, and a window takes only as many as fit in it by estimated air
//! time. The rest of the cycle is left to the video link; reception runs
//! throughout.

use std::collections::VecDeque;

use ados_wfb_engine::OutFrame;

/// One video-and-mesh cycle on a shared adapter, microseconds.
pub const CYCLE_US: u64 = 50_000;
/// Frames held for the coming windows; past it the oldest are dropped
/// (batman-adv and IP above retry).
const MAX_HELD: usize = 256;

/// Estimated time on the air of a frame of `bytes` at the mesh rate, MCS 1
/// at 13 Mbit/s: preamble and channel access, then the payload.
pub fn airtime_us(bytes: usize) -> u64 {
    50 + (8 * bytes as u64).div_ceil(13)
}

/// The start and end of the mesh window of the cycle `now_us` falls in: the
/// last `pct` percent of it.
pub fn window_us(now_us: u64, pct: u8) -> (u64, u64) {
    let end = (now_us / CYCLE_US + 1) * CYCLE_US;
    (end - CYCLE_US * u64::from(pct) / 100, end)
}

/// The carrier's transmit queue. Times are microseconds on one monotonic
/// clock.
#[derive(Debug)]
pub struct MeshQueue {
    /// The mesh share of a shared adapter; `None` on a dedicated one, which
    /// sends at any time.
    share_pct: Option<u8>,
    held: VecDeque<OutFrame>,
    /// When the frames already released have left the air.
    busy_until_us: u64,
}

impl MeshQueue {
    pub fn new(share_pct: Option<u8>) -> Self {
        Self {
            share_pct,
            held: VecDeque::new(),
            busy_until_us: 0,
        }
    }

    /// Take over `frames`.
    pub fn push(&mut self, frames: &mut Vec<OutFrame>) {
        self.held.extend(frames.drain(..));
        let excess = self.held.len().saturating_sub(MAX_HELD);
        self.held.drain(..excess);
    }

    /// The next frame to send at `now_us`: on a shared adapter only inside the
    /// window and only if it leaves the air before the window ends.
    pub fn pop(&mut self, now_us: u64) -> Option<OutFrame> {
        let next = self.held.front()?;
        if let Some(pct) = self.share_pct {
            let (start, end) = window_us(now_us, pct);
            let done = now_us.max(self.busy_until_us) + airtime_us(next.mpdu.len());
            if now_us < start || done > end {
                return None;
            }
            self.busy_until_us = done;
        }
        self.held.pop_front()
    }

    /// When the next window opens after `now_us`; `None` with nothing held.
    pub fn next_window_us(&self, now_us: u64) -> Option<u64> {
        let pct = self.share_pct.filter(|_| !self.held.is_empty())?;
        let (start, _) = window_us(now_us, pct);
        Some(if now_us < start {
            start
        } else {
            start + CYCLE_US
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The longest frame the mesh sends: a full tunnel payload with its
    /// 802.11, block, tag and packet headers.
    const FULL: usize = ados_wfb_engine::TUNNEL_MTU + 60;

    fn frames(n: usize, bytes: usize) -> Vec<OutFrame> {
        (0..n)
            .map(|i| OutFrame {
                mpdu: vec![i as u8; bytes],
                rate: super::super::rate(),
            })
            .collect()
    }

    /// Release everything the queue gives at `now_us`, first bytes returned.
    fn drain(q: &mut MeshQueue, now_us: u64) -> Vec<u8> {
        std::iter::from_fn(|| q.pop(now_us))
            .map(|f| f.mpdu[0])
            .collect()
    }

    #[test]
    fn the_window_is_the_tail_of_each_cycle() {
        assert_eq!(window_us(0, 20), (40_000, 50_000));
        assert_eq!(window_us(49_999, 20), (40_000, 50_000));
        assert_eq!(window_us(50_000, 20), (90_000, 100_000));
        assert_eq!(window_us(0, 5), (47_500, 50_000));
    }

    #[test]
    fn at_the_smallest_share_a_held_frame_leaves_within_one_cycle() {
        // Whenever it arrives, and with the wake-up a millisecond late.
        for arrived in (0..CYCLE_US).step_by(250) {
            let mut q = MeshQueue::new(Some(5));
            q.push(&mut frames(1, FULL));
            if q.pop(arrived).is_some() {
                assert!(arrived >= 47_500);
                continue;
            }
            let woken = q.next_window_us(arrived).unwrap() + 1_000;
            assert!(q.pop(woken).is_some(), "arrived {arrived}");
            assert!(woken + airtime_us(FULL) <= arrived + CYCLE_US + 2_500);
        }
    }

    #[test]
    fn a_window_takes_only_what_fits_and_the_rest_waits_in_order() {
        let mut q = MeshQueue::new(Some(5));
        q.push(&mut frames(5, FULL));
        assert!(drain(&mut q, 47_499).is_empty(), "the window is closed");
        let sent = drain(&mut q, 47_500);
        assert_eq!(sent, [0, 1]);
        assert!(sent.len() as u64 * airtime_us(FULL) <= 2_500);
        // Later in the same window the released frames still hold the air.
        assert!(drain(&mut q, 48_500).is_empty());
        assert_eq!(q.next_window_us(48_500), Some(97_500));
        assert_eq!(drain(&mut q, 97_500), [2, 3]);
        assert_eq!(drain(&mut q, 147_500), [4]);
        assert_eq!(q.next_window_us(147_600), None);
    }

    #[test]
    fn a_dedicated_adapter_sends_at_once() {
        let mut q = MeshQueue::new(None);
        q.push(&mut frames(5, FULL));
        assert_eq!(drain(&mut q, 0), [0, 1, 2, 3, 4]);
        assert_eq!(q.next_window_us(0), None);
    }

    #[test]
    fn a_full_queue_drops_the_oldest() {
        let mut q = MeshQueue::new(Some(50));
        q.push(&mut frames(MAX_HELD, 40));
        q.push(&mut frames(1, 40));
        assert_eq!(q.held.len(), MAX_HELD);
        assert_eq!(q.pop(25_000).unwrap().mpdu[0], 1);
    }
}
