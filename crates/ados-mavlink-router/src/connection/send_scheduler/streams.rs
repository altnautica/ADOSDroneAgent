//! The stream-rate requests: when the table is asked for, and the pacing.
//!
//! Requests wait in a queue and at most [`STREAM_ASKS_PER_TICK`] leave per
//! one-second tick. A whole table in one write overruns the receiver of a
//! flight controller whose UART has no DMA: it loses bytes, and with them
//! requests and whatever client command arrived next.

use std::collections::VecDeque;

use super::rates::STREAM_GROUPS;
use super::ticks::RequestLane;
use super::*;
use crate::connection::imu_fallback::{MSG_HIGHRES_IMU, MSG_RAW_IMU, RAW_IMU_FALLBACK_HZ};
use crate::connection::locked;

/// Adaptive stream-request cadence.
const STREAM_MIN: Duration = Duration::from_secs(10);
pub(super) const STREAM_DEFAULT: Duration = Duration::from_secs(30);
const STREAM_MAX: Duration = Duration::from_secs(60);
const STREAM_STALL: Duration = Duration::from_secs(5);
const STREAM_HEALTHY: Duration = Duration::from_secs(2);
const STREAM_STEP: Duration = Duration::from_secs(5);

/// Stream requests sent per request tick.
pub(super) const STREAM_ASKS_PER_TICK: usize = 3;

/// One queued stream request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum StreamAsk {
    /// Stream this message id at this rate, Hz.
    Rate(u32, f32),
    /// Hand this message id back to the FC's default rate.
    Restore(u32),
    /// A legacy `REQUEST_DATA_STREAM` group and its rate, Hz.
    Group(u8, u16),
}

impl FcConnection {
    /// Adaptive stream request. Picks the interval from how long the vehicle
    /// has streamed nothing but its HEARTBEAT (a stalled link, or an FC that
    /// rebooted and forgot its intervals, re-requests fast; a streaming link
    /// relaxes toward the max), then queues the per-message rates again when the
    /// interval elapses. Between those, a stream missing while the others flow
    /// is asked for on its own (`StreamWatch`), and given up as unsupported
    /// after three unanswered asks. Each tick sends the next
    /// [`STREAM_ASKS_PER_TICK`] queued requests.
    /// Nothing is requested before the FC identity is latched; the first latch
    /// and an identity change re-request at once, addressed to the FC.
    pub async fn tick_streams(&self) {
        if !self.takes_requests() {
            return;
        }
        let Some(fc) = self.learned_fc_identity() else {
            return;
        };
        let idle = self.last_msg_idle();
        let interval = {
            let mut interval = locked(&self.sched.stream_interval);
            *interval = if idle >= STREAM_STALL {
                STREAM_MIN
            } else if idle <= STREAM_HEALTHY {
                (*interval + STREAM_STEP).min(STREAM_MAX)
            } else {
                *interval
            };
            *interval
        };
        // The table follows the profile and the capture marker; within the
        // capture table HIGHRES_IMU gives way to RAW_IMU when the FC never
        // answered it.
        let now = self.clock.now();
        let rates = stream_rates(&self.cfg.profile, self.sensor_streams.capture_active());
        let capture_table = rates.iter().any(|&(id, _)| id == MSG_HIGHRES_IMU);
        let raw = capture_table && self.sensor_streams.poll(now);
        let table: Vec<(u32, f32)> = rates
            .iter()
            .map(|&(id, hz)| {
                if raw && id == MSG_HIGHRES_IMU {
                    (MSG_RAW_IMU, RAW_IMU_FALLBACK_HZ)
                } else {
                    (id, hz)
                }
            })
            .collect();
        let flowing = idle < STREAM_STALL;
        let retargeted = self.retarget(RequestLane::Streams, fc);
        // A refresh waits for the queue to empty: a cadence shorter than the
        // table takes to send would otherwise never get past its head.
        let sent_out = locked(&self.sched.stream_queue).is_empty();
        let refresh_due =
            locked(&self.sched.last_stream_req).is_none_or(|t| self.clock.since(t) >= interval);
        if retargeted || self.sensor_streams.changed(&table) || (sent_out && refresh_due) {
            self.queue_stream_table(&table, capture_table, retargeted, now);
        } else if sent_out && flowing {
            // One stream missing while the rest flow (a request the link
            // lost, a stream the FC dropped): ask for just that one, without
            // waiting out the relaxed refresh. A stalled link is the whole
            // table's business, above.
            let missing = self.stream_watch.missing(now);
            locked(&self.sched.stream_queue).extend(
                table
                    .iter()
                    .filter(|&&(id, _)| missing.contains(&id))
                    .map(|&(id, hz)| StreamAsk::Rate(id, hz)),
            );
        }
        for _ in 0..STREAM_ASKS_PER_TICK {
            let ask = locked(&self.sched.stream_queue).pop_front();
            let Some(ask) = ask else {
                break;
            };
            self.send_stream_ask(fc, ask, now, flowing).await;
        }
    }

    /// Queue the whole `table`, replacing what is still queued of an earlier
    /// one. Every stream it no longer asks for is handed back to the FC's
    /// default rate: the FC otherwise keeps streaming it at the old rate, and a
    /// stop (-1) would also kill the default streams ArduPilot sends from its
    /// SRx parameters until the FC reboots.
    fn queue_stream_table(
        &self,
        table: &[(u32, f32)],
        capture_table: bool,
        retargeted: bool,
        now: Instant,
    ) {
        let mut asks: VecDeque<StreamAsk> = table
            .iter()
            .map(|&(id, hz)| StreamAsk::Rate(id, hz))
            .collect();
        let mut queue = locked(&self.sched.stream_queue);
        if !retargeted {
            // Hand-backs the replaced queue had not sent yet.
            asks.extend(queue.iter().copied().filter(
                |a| matches!(a, StreamAsk::Restore(id) if !table.iter().any(|&(t, _)| t == *id)),
            ));
        }
        asks.extend(
            self.sensor_streams
                .dropped_by(table)
                .into_iter()
                .map(StreamAsk::Restore),
        );
        // The legacy `REQUEST_DATA_STREAM` groups, off by default: ArduPilot
        // honors both mechanisms and then streams about twice what was asked
        // for (66.5 frames/s measured against 29 requested). The flag is for a
        // firmware that answers only the legacy request.
        if self.cfg.legacy_stream_request {
            asks.extend(STREAM_GROUPS.iter().map(|&(g, hz)| StreamAsk::Group(g, hz)));
        }
        *queue = asks;
        drop(queue);
        self.sensor_streams.requested(capture_table, table, now);
        self.stream_watch.track(table);
        *locked(&self.sched.last_stream_req) = Some(now);
    }

    /// Send one queued request to the FC `fc`.
    ///
    /// `#[allow(deprecated)]`: the legacy group request is spec-superseded and
    /// sent on purpose (see [`Self::queue_stream_table`]).
    #[allow(deprecated)]
    async fn send_stream_ask(&self, fc: (u8, u8), ask: StreamAsk, now: Instant, flowing: bool) {
        match ask {
            StreamAsk::Rate(id, hz) => {
                if self.send_message_interval(fc, id, 1_000_000.0 / hz).await {
                    self.stream_watch.asked(id, now, flowing);
                }
            }
            StreamAsk::Restore(id) => {
                self.send_message_interval(fc, id, 0.0).await;
            }
            StreamAsk::Group(group, hz) => {
                let req = MavMessage::REQUEST_DATA_STREAM(REQUEST_DATA_STREAM_DATA {
                    target_system: fc.0,
                    target_component: fc.1,
                    req_stream_id: group,
                    req_message_rate: hz,
                    start_stop: 1,
                });
                self.send_msg(&req).await;
            }
        }
    }

    /// `MAV_CMD_SET_MESSAGE_INTERVAL` for `msg_id` to the FC `fc` (system id,
    /// component id): `interval_us` between messages, 0 to restore the FC's
    /// default rate, or -1 to stop the message. Returns whether it was written.
    pub(super) async fn send_message_interval(
        &self,
        fc: (u8, u8),
        msg_id: u32,
        interval_us: f32,
    ) -> bool {
        let cmd = MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            target_system: fc.0,
            target_component: fc.1,
            command: MavCmd::MAV_CMD_SET_MESSAGE_INTERVAL,
            confirmation: 0,
            param1: msg_id as f32,
            param2: interval_us,
            param3: 0.0,
            param4: 0.0,
            param5: 0.0,
            param6: 0.0,
            param7: 0.0,
        });
        self.send_msg(&cmd).await
    }
}
