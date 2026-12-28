//! The uplink queue of one drone's link.
//!
//! Bounded and never waited on, so a drone that stops reading costs only its
//! own frames. When it fills, the oldest frame of a stream that will be sent
//! again (sticks, heartbeats, corrections) makes room. A command makes room for
//! nothing: with no such frame left it is refused, counted and logged.
//!
//! A frame that waited longer than [`MAX_AGE`] is not sent. A stick position or
//! an arm command that reaches an aircraft late is worse than one that never
//! does, and the sender has already seen it go unanswered. Of the sticks only
//! the newest waits.
//!
//! When the radio takes the drone over, the commands still waiting go there
//! ([`LinkQueue::hand_over`]). One already written is never sent again: the
//! drone may have it. Those written too late to be sure of when the connection
//! ends are counted as unconfirmed.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use ados_link_model::link_choice::{WIFI_ASK_AFTER, WIFI_LOST_AFTER};
use ados_protocol::mavlink::{msg_id, sys_comp};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::connection::{locked, FC_MAX_SINGLE_WRITE};

const DEPTH: usize = 256;

/// The longest a frame may wait for the link: past it the link counts as lost,
/// and the radio has taken the drone over if it hears it.
const MAX_AGE: Duration = WIFI_LOST_AFTER;
/// How long a written command is remembered: longer than a loss takes to show.
const WRITTEN_FOR: Duration = Duration::from_secs(2);

/// Where an aircraft is being steered to: MANUAL_CONTROL, RC_CHANNELS_OVERRIDE
/// and the attitude and position setpoints. A newer one replaces it.
const STICK_MESSAGES: [u32; 5] = [69, 70, 82, 84, 86];
/// Messages that are sent again by themselves: HEARTBEAT, SYSTEM_TIME, TIMESYNC
/// and GPS_RTCM_DATA.
const REPEATED_MESSAGES: [u32; 4] = [0, 2, 111, 233];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The message id and the sender whose earlier frame it replaces.
    Stick(u32, Option<(u8, u8)>),
    Repeated,
    Command,
}

impl Kind {
    fn of(frame: &[u8]) -> Self {
        match msg_id(frame) {
            Some(id) if STICK_MESSAGES.contains(&id) => Self::Stick(id, sys_comp(frame)),
            Some(id) if REPEATED_MESSAGES.contains(&id) => Self::Repeated,
            _ => Self::Command,
        }
    }
}

struct Queued {
    bytes: Vec<u8>,
    kind: Kind,
    at: Instant,
}

#[derive(Default)]
struct Frames {
    waiting: VecDeque<Queued>,
    /// When each command of the last [`WRITTEN_FOR`] was written.
    written: VecDeque<Instant>,
}

#[derive(Default)]
pub(super) struct LinkQueue {
    frames: Mutex<Frames>,
    ready: Notify,
    sent: AtomicU64,
    shed: AtomicU64,
    commands_lost: AtomicU64,
    commands_unconfirmed: AtomicU64,
}

impl LinkQueue {
    fn frames(&self) -> MutexGuard<'_, Frames> {
        locked(&self.frames)
    }

    /// Queue one whole frame.
    pub(super) fn push(&self, frame: &[u8]) {
        let kind = Kind::of(frame);
        {
            let mut frames = self.frames();
            let waiting = &mut frames.waiting;
            if matches!(kind, Kind::Stick(..)) {
                if let Some(older) = waiting.iter().position(|q| q.kind == kind) {
                    waiting.remove(older);
                    self.shed.fetch_add(1, Ordering::Relaxed);
                }
            }
            if waiting.len() >= DEPTH {
                match waiting.iter().position(|q| q.kind != Kind::Command) {
                    Some(oldest) => {
                        waiting.remove(oldest);
                        self.shed.fetch_add(1, Ordering::Relaxed);
                    }
                    None => {
                        self.lose(kind, "queue_full");
                        return;
                    }
                }
            }
            waiting.push_back(Queued {
                bytes: frame.to_vec(),
                kind,
                at: Instant::now(),
            });
        }
        self.ready.notify_one();
    }

    /// The next frames to send, oldest first, joined into one write of at most
    /// [`FC_MAX_SINGLE_WRITE`] bytes. Waits for one. Cancel safe.
    pub(super) async fn next(&self) -> Vec<u8> {
        loop {
            let ready = self.ready.notified();
            let batch = self.take();
            if !batch.is_empty() {
                return batch;
            }
            ready.await;
        }
    }

    fn take(&self) -> Vec<u8> {
        let mut batch = Vec::new();
        let now = Instant::now();
        let mut frames = self.frames();
        let Frames { waiting, written } = &mut *frames;
        while written
            .front()
            .is_some_and(|at| now.duration_since(*at) > WRITTEN_FOR)
        {
            written.pop_front();
        }
        while let Some(next) = waiting.front() {
            let late = now.duration_since(next.at) > MAX_AGE;
            if !late && !batch.is_empty() && batch.len() + next.bytes.len() > FC_MAX_SINGLE_WRITE {
                break;
            }
            let Some(next) = waiting.pop_front() else {
                break;
            };
            if late {
                self.lose(next.kind, "waited_too_long");
                continue;
            }
            batch.extend_from_slice(&next.bytes);
            self.sent.fetch_add(1, Ordering::Relaxed);
            if next.kind == Kind::Command {
                written.push_back(now);
            }
        }
        batch
    }

    /// The radio takes the drone over: move the commands that were not written
    /// yet to `radio`, in order. Sticks and repeated frames are dropped, the
    /// newer ones are on their way there.
    pub(super) fn hand_over(&self, slot: u8, radio: &mut Vec<u8>) {
        let waiting = std::mem::take(&mut self.frames().waiting);
        let mut moved = 0u32;
        for held in waiting {
            if held.kind != Kind::Command || held.at.elapsed() > MAX_AGE {
                self.lose(held.kind, "waited_too_long");
                continue;
            }
            radio.extend_from_slice(&held.bytes);
            moved += 1;
        }
        if moved > 0 {
            tracing::warn!(slot, moved, "fleet_lan_commands_moved_to_radio");
        }
    }

    /// The connection ended after the drone had been silent for `silent`. The
    /// commands waiting stay for the radio to take over, or run out; the rest is
    /// dropped. A command written less than [`WIFI_ASK_AFTER`] before that
    /// silence, or during it, may not have reached the drone.
    pub(super) fn closed(&self, slot: u8, silent: Duration) {
        let written = {
            let mut frames = self.frames();
            frames.waiting.retain(|q| {
                let keep = q.kind == Kind::Command;
                if !keep {
                    self.lose(q.kind, "link_closed");
                }
                keep
            });
            std::mem::take(&mut frames.written)
        };
        let unconfirmed = written
            .iter()
            .filter(|at| at.elapsed() < silent + WIFI_ASK_AFTER)
            .count() as u64;
        if unconfirmed > 0 {
            self.commands_unconfirmed
                .fetch_add(unconfirmed, Ordering::Relaxed);
            tracing::warn!(slot, unconfirmed, "fleet_lan_commands_unconfirmed");
        }
    }

    /// The link is given up for good.
    pub(super) fn discard(&self) {
        let waiting = std::mem::take(&mut self.frames().waiting);
        for lost in waiting {
            self.lose(lost.kind, "link_removed");
        }
    }

    fn lose(&self, kind: Kind, reason: &'static str) {
        if kind == Kind::Command {
            self.commands_lost.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(reason, "fleet_lan_command_lost");
        } else {
            self.shed.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Frames handed to the link. Cumulative.
    pub(super) fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Sticks and repeated frames dropped. Cumulative.
    pub(super) fn shed(&self) -> u64 {
        self.shed.load(Ordering::Relaxed)
    }

    /// Commands that never left. Cumulative.
    pub(super) fn commands_lost(&self) -> u64 {
        self.commands_lost.load(Ordering::Relaxed)
    }

    /// Commands written just before Wi-Fi was lost, which the drone may or may
    /// not have. Cumulative.
    pub(super) fn commands_unconfirmed(&self) -> u64 {
        self.commands_unconfirmed.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A v2 frame of message `id` whose sequence is `seq`.
    fn message(id: u32, seq: u8) -> Vec<u8> {
        let mut f = vec![0xFD, 8, 0, 0, seq, 255, 190, 0, 0, 0];
        f[7..10].copy_from_slice(&id.to_le_bytes()[..3]);
        f.extend([1; 10]);
        f
    }

    #[tokio::test]
    async fn a_full_queue_sheds_a_heartbeat_first_and_never_loses_a_command_silently() {
        let q = LinkQueue::default();
        q.push(&message(76, 0));
        q.push(&message(0, 1));
        for _ in 2..DEPTH {
            q.push(&message(76, 2));
        }
        q.push(&message(76, 3));
        assert_eq!((q.shed(), q.commands_lost()), (1, 0), "the heartbeat went");
        q.push(&message(76, 4));
        q.push(&message(69, 5));
        assert_eq!((q.shed(), q.commands_lost()), (2, 1));

        let first = q.next().await;
        assert!(first.starts_with(&message(76, 0)), "oldest first");
        assert!(first.len() <= FC_MAX_SINGLE_WRITE);
        while !q.frames().waiting.is_empty() {
            q.next().await;
        }
        assert_eq!(q.sent(), DEPTH as u64);
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_that_waited_too_long_is_dropped_and_counted() {
        let q = LinkQueue::default();
        q.push(&message(76, 0));
        tokio::time::advance(MAX_AGE + Duration::from_millis(1)).await;
        q.push(&message(76, 1));
        assert_eq!(q.next().await, message(76, 1));
        assert_eq!(q.commands_lost(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_link_keeps_the_commands_for_the_radio() {
        let q = LinkQueue::default();
        q.push(&message(76, 0));
        q.next().await;
        for frame in [message(76, 1), message(69, 2)] {
            q.push(&frame);
        }
        q.closed(1, Duration::ZERO);
        assert_eq!((q.commands_unconfirmed(), q.shed()), (1, 1));
        let mut radio = Vec::new();
        q.hand_over(1, &mut radio);
        assert_eq!(radio, message(76, 1));
        assert_eq!((q.commands_unconfirmed(), q.commands_lost()), (1, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_newest_stick_waits_and_not_for_long() {
        let q = LinkQueue::default();
        for seq in 0..50 {
            q.push(&message(69, seq));
        }
        q.push(&message(70, 60));
        let both = [message(69, 49), message(70, 60)].concat();
        assert_eq!(q.next().await, both);
        q.push(&message(69, 61));
        tokio::time::advance(MAX_AGE + Duration::from_millis(1)).await;
        q.push(&message(76, 62));
        assert_eq!(q.next().await, message(76, 62), "the old stick is gone");
    }

    #[tokio::test(start_paused = true)]
    async fn at_a_loss_unsent_commands_move_once_and_written_ones_never() {
        let q = LinkQueue::default();
        q.push(&message(76, 0));
        q.next().await;
        // Heard long enough after it: the drone has that one.
        tokio::time::advance(Duration::from_millis(350)).await;
        q.push(&message(76, 1));
        q.next().await;
        tokio::time::advance(Duration::from_millis(400)).await;
        for frame in [
            message(11, 2),
            message(69, 3),
            message(0, 4),
            message(76, 5),
        ] {
            q.push(&frame);
        }
        let mut radio = Vec::new();
        q.hand_over(1, &mut radio);
        assert_eq!(radio, [message(11, 2), message(76, 5)].concat());
        assert_eq!(q.shed(), 2, "newer sticks and heartbeats follow");
        q.closed(1, Duration::from_millis(450));
        assert_eq!((q.commands_unconfirmed(), q.commands_lost()), (1, 0));

        radio.clear();
        q.hand_over(1, &mut radio);
        q.closed(1, Duration::from_millis(450));
        assert!(radio.is_empty() && q.commands_unconfirmed() == 1);
    }
}
