//! The active download: `MISSION_REQUEST_LIST`, `MISSION_REQUEST_INT` per
//! seq, `MISSION_ACK`, with its timers and retries.

use std::time::Instant;

use ados_protocol::ipc::supervise::RETRY_INTERVAL;
use ados_protocol::mavlink::ardupilotmega::{
    MavMessage, MavMissionResult, MISSION_ACK_DATA, MISSION_REQUEST_INT_DATA,
    MISSION_REQUEST_LIST_DATA,
};

use super::{MirrorCore, ITEM_TIMEOUT, QUIET_BEFORE_DOWNLOAD, RETRIES};

/// Where an active download stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Download {
    Idle,
    /// Waiting for MISSION_COUNT.
    List {
        sent: Instant,
        tries: u8,
    },
    /// Waiting for item `seq`.
    Item {
        seq: u16,
        sent: Instant,
        tries: u8,
    },
}

impl MirrorCore {
    fn fc_target(&self) -> (u8, u8) {
        self.vehicle.unwrap_or((1, 1))
    }

    pub(super) fn after_count(&mut self, now: Instant) -> Vec<MavMessage> {
        if let Some(empty) = self.fc_capture.take_if(|c| c.count == 0) {
            self.adopt(empty);
            return self.finish_download();
        }
        self.request_item(0, now, 0)
    }

    pub(super) fn request_item(&mut self, seq: u16, now: Instant, tries: u8) -> Vec<MavMessage> {
        let count = self.fc_capture.as_ref().map_or(0, |c| c.count);
        if seq >= count {
            // The run completed (adoption happens on the last item).
            return self.finish_download();
        }
        self.download = Download::Item {
            seq,
            sent: now,
            tries,
        };
        let (ts, tc) = self.fc_target();
        vec![MavMessage::MISSION_REQUEST_INT(MISSION_REQUEST_INT_DATA {
            seq,
            target_system: ts,
            target_component: tc,
        })]
    }

    pub(super) fn finish_download(&mut self) -> Vec<MavMessage> {
        self.download = Download::Idle;
        self.downloads_ok += 1;
        let (ts, tc) = self.fc_target();
        vec![MavMessage::MISSION_ACK(MISSION_ACK_DATA {
            target_system: ts,
            target_component: tc,
            mavtype: MavMissionResult::MAV_MISSION_ACCEPTED,
        })]
    }

    fn fail_download(&mut self, now: Instant) {
        self.download = Download::Idle;
        self.downloads_failed += 1;
        self.want_download = true;
        self.not_before = Some(now + RETRY_INTERVAL);
    }

    /// Advance timers and start a wanted download; returns frames to send.
    pub fn tick(&mut self, now: Instant) -> Vec<MavMessage> {
        self.sync_home_slot();
        for cap in [&mut self.fc_capture, &mut self.upload_capture] {
            if cap.as_ref().is_some_and(|c| c.stale(now)) {
                *cap = None;
            }
        }
        let (ts, tc) = self.fc_target();
        match self.download {
            Download::List { sent, tries }
                if now.saturating_duration_since(sent) >= ITEM_TIMEOUT =>
            {
                if tries >= RETRIES {
                    self.fail_download(now);
                } else {
                    self.download = Download::List {
                        sent: now,
                        tries: tries + 1,
                    };
                    return vec![request_list(ts, tc)];
                }
            }
            Download::Item { seq, sent, tries }
                if now.saturating_duration_since(sent) >= ITEM_TIMEOUT =>
            {
                if tries >= RETRIES {
                    self.fail_download(now);
                } else {
                    return self.request_item(seq, now, tries + 1);
                }
            }
            _ => {}
        }
        let quiet = self
            .foreign_at
            .is_none_or(|at| now.saturating_duration_since(at) >= QUIET_BEFORE_DOWNLOAD);
        if self.download == Download::Idle
            && self.want_download
            && self.vehicle.is_some()
            && quiet
            && self.not_before.is_none_or(|t| now >= t)
        {
            self.want_download = false;
            self.not_before = None;
            self.download = Download::List {
                sent: now,
                tries: 0,
            };
            return vec![request_list(ts, tc)];
        }
        Vec::new()
    }
}

fn request_list(ts: u8, tc: u8) -> MavMessage {
    MavMessage::MISSION_REQUEST_LIST(MISSION_REQUEST_LIST_DATA {
        target_system: ts,
        target_component: tc,
    })
}
