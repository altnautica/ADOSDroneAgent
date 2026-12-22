//! The mission mirror: the router's copy of the flight controller's main
//! mission, and the mission state computed from the frames the router sees.
//!
//! **Passive capture.** An FC-emitted `MISSION_COUNT` followed by the complete
//! `MISSION_ITEM_INT` run (a ground station downloading, or this mirror's own
//! download) replaces the items. A client upload through the router is captured
//! from the client's items and adopted when the FC accepts it.
//!
//! **Active download**, as this router's own component, through its own send
//! path: `MISSION_REQUEST_LIST`, `MISSION_REQUEST_INT` per seq, `MISSION_ACK`.
//! Triggered at the first FC heartbeat, after an upload the passive capture
//! could not complete, and when `MISSION_CURRENT.total` disagrees with the
//! mirror. It starts only when no other component has had a transfer in flight
//! for [`QUIET_BEFORE_DOWNLOAD`], aborts the moment one appears, waits
//! [`ITEM_TIMEOUT`] per reply with [`RETRIES`] retries, and tries again a fixed
//! [`RETRY_INTERVAL`] after a failure.
//!
//! The core ([`MirrorCore`]) is synchronous and clock-injected; the task in
//! [`run`] feeds it frames and ticks and writes the result into the
//! [`VehicleState`] the state socket publishes.

mod capture;
mod download;
mod snapshot;
pub mod status;
mod task;
pub mod wire;

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use ados_protocol::flight_modes::{ArduPilotFirmware, MAV_AUTOPILOT_PX4};
use ados_protocol::mavlink::ardupilotmega::MavMessage;

use capture::Capture;
use download::Download;
use status::{MissionTracker, ModeTable};
use wire::{MissionCurrent, RawMsg};

pub use capture::Mirror;
pub use snapshot::{GlobalFix, VehiclePosition};
pub use task::run;

/// Quiet period required before a download starts.
pub const QUIET_BEFORE_DOWNLOAD: Duration = Duration::from_secs(3);
/// How long one request waits for its reply.
pub const ITEM_TIMEOUT: Duration = Duration::from_secs(1);
/// Retries per request before the download fails.
pub const RETRIES: u8 = 3;
/// The mirror file under the runtime directory, rewritten on every change of
/// the mirror. The mission state is not in it: that lives in the state
/// snapshot, which is current to 100 ms.
pub const MIRROR_FILE: &str = "mission-mirror.json";
/// Largest mission the mirror holds.
pub const MAX_ITEMS: usize = 1024;

/// The synchronous mirror and mission-state core.
#[derive(Debug)]
pub struct MirrorCore {
    /// This router's own `(system, component)`.
    ours: (u8, u8),
    /// The vehicle `(system, component)`, latched from its HEARTBEAT.
    vehicle: Option<(u8, u8)>,
    autopilot: u8,
    mav_type: u8,
    armed: bool,
    custom_mode: u32,
    firmware: Option<ArduPilotFirmware>,
    position: VehiclePosition,
    pub mirror: Mirror,
    fc_capture: Option<Capture>,
    upload_capture: Option<Capture>,
    download: Download,
    want_download: bool,
    not_before: Option<Instant>,
    foreign_at: Option<Instant>,
    pub tracker: MissionTracker,
    last_total: Option<u16>,
    last_seq_probe: Option<u16>,
    /// Download outcomes, for the tests and the log.
    pub downloads_ok: u32,
    pub downloads_failed: u32,
}

impl MirrorCore {
    pub fn new(ours: (u8, u8)) -> Self {
        Self {
            ours,
            vehicle: None,
            autopilot: 0,
            mav_type: 0,
            armed: false,
            custom_mode: 0,
            firmware: None,
            position: VehiclePosition::default(),
            mirror: Mirror {
                home_slot: ModeTable::Other.home_slot(),
                ..Mirror::default()
            },
            fc_capture: None,
            upload_capture: None,
            download: Download::Idle,
            want_download: false,
            not_before: None,
            foreign_at: None,
            tracker: MissionTracker::default(),
            last_total: None,
            last_seq_probe: None,
            downloads_ok: 0,
            downloads_failed: 0,
        }
    }

    /// The firmware the FC banner named, from the state aggregator.
    pub fn set_firmware(&mut self, fw: Option<ArduPilotFirmware>) {
        self.firmware = fw;
    }

    /// The vehicle's own position, from the state aggregator.
    pub fn set_position(&mut self, position: VehiclePosition) {
        self.position = position;
    }

    pub fn table(&self) -> ModeTable {
        if u32::from(self.autopilot) == MAV_AUTOPILOT_PX4 as u32 {
            return ModeTable::Px4;
        }
        // A multirotor type with no banner yet is taken as Copter here: this
        // only labels the mission state, it never encodes a mode command.
        match self
            .firmware
            .or(ArduPilotFirmware::from_mav_type(i64::from(self.mav_type)))
        {
            Some(ArduPilotFirmware::Copter) => ModeTable::Copter,
            Some(ArduPilotFirmware::Plane) => ModeTable::Plane,
            _ => ModeTable::Other,
        }
    }

    fn is_vehicle(&self, m: &RawMsg<'_>) -> bool {
        self.vehicle == Some((m.sys, m.comp))
    }

    fn mark_foreign(&mut self, now: Instant) {
        self.foreign_at = Some(now);
        if self.download != Download::Idle {
            // Someone else started a transfer: get out of its way.
            self.download = Download::Idle;
            self.want_download = true;
            self.not_before = None;
        }
    }

    fn adopt(&mut self, capture: Capture) {
        self.mirror.rev = self.mirror.rev.wrapping_add(1);
        self.mirror.present = true;
        self.mirror.items = capture.items.into_values().collect();
        // A complete run is as good as our own download.
        if self.download == Download::Idle {
            self.want_download = false;
        }
    }

    /// Whether item 0 is the home slot follows the firmware, which can be
    /// named after the mission was mirrored: the file changes with it, so the
    /// revision moves too.
    fn sync_home_slot(&mut self) {
        let home_slot = self.table().home_slot();
        if self.mirror.home_slot != home_slot {
            self.mirror.home_slot = home_slot;
            if self.mirror.present {
                self.mirror.rev = self.mirror.rev.wrapping_add(1);
            }
        }
    }

    /// One frame off the FC link.
    pub fn on_fc_frame(&mut self, m: &RawMsg<'_>, now: Instant) -> Vec<MavMessage> {
        use wire::*;
        if m.msg_id == MSG_HEARTBEAT {
            let autopilot = m.u8_at(5);
            let mav_type = m.u8_at(4);
            // MAV_AUTOPILOT_INVALID (8) and MAV_TYPE_GCS (6) are not vehicles.
            if autopilot != 8 && mav_type != 6 {
                let first = self.vehicle.is_none();
                self.vehicle = Some((m.sys, m.comp));
                self.autopilot = autopilot;
                self.mav_type = mav_type;
                let mode = m.u32_at(0);
                // Entering a mission mode with nothing mirrored: the plan
                // reached the FC some way the router could not see (another
                // link, or firmware that reports no `total`).
                if mode != self.custom_mode
                    && self.table().in_auto(mode)
                    && self.mirror.items.len() <= usize::from(self.table().home_slot())
                {
                    self.want_download = true;
                }
                self.custom_mode = mode;
                self.armed = m.u8_at(6) & 0x80 != 0;
                if first {
                    self.want_download = true;
                }
            }
            return Vec::new();
        }
        if !self.is_vehicle(m) {
            return Vec::new();
        }
        match m.msg_id {
            MSG_MISSION_CURRENT => {
                let mc = MissionCurrent::decode(m);
                self.tracker.on_mission_current(mc, now);
                self.check_total(mc);
                self.check_seq(mc.seq);
            }
            MSG_MISSION_ITEM_REACHED => self.tracker.on_item_reached(m.u16_at(0)),
            MSG_COMMAND_ACK if m.u16_at(0) == 193 => {
                self.tracker.on_pause_ack(m.u8_at(2) == 0, now);
            }
            MSG_MISSION_COUNT if mission_type(m) == 0 => {
                if target(m).1 != self.ours.1 {
                    self.mark_foreign(now);
                }
                self.fc_capture = Some(Capture::new(m.u16_at(0), now));
                if target(m).1 == self.ours.1 {
                    if let Download::List { .. } = self.download {
                        return self.after_count(now);
                    }
                }
            }
            MSG_MISSION_ITEM_INT if mission_type(m) == 0 => {
                let item = ItemInt::decode(m);
                let ours = target(m).1 == self.ours.1;
                if let Some(cap) = self.fc_capture.as_mut() {
                    cap.put(item, now);
                }
                if let Some(cap) = self.fc_capture.take_if(|c| c.complete()) {
                    self.adopt(cap);
                    if ours && self.download != Download::Idle {
                        return self.finish_download();
                    }
                    return Vec::new();
                }
                if ours {
                    if let Download::Item { seq, .. } = self.download {
                        if item.seq == seq {
                            return self.request_item(seq + 1, now, 0);
                        }
                    }
                }
            }
            MSG_MISSION_REQUEST_INT | MSG_MISSION_REQUEST if target(m).1 != self.ours.1 => {
                self.mark_foreign(now);
            }
            MSG_MISSION_ACK if mission_type(m) == 0 && target(m).1 != self.ours.1 => {
                let accepted = m.u8_at(2) == 0;
                if self.tracker.on_fc_mission_ack(accepted, now) {
                    match self.upload_capture.take().filter(Capture::complete) {
                        Some(cap) => self.adopt(cap),
                        None => self.want_download = true,
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// One frame a client sent toward the FC through the router.
    pub fn on_client_frame(&mut self, m: &RawMsg<'_>, now: Instant) {
        use wire::*;
        match m.msg_id {
            MSG_COMMAND_LONG if m.u16_at(28) == 193 => {
                let p1 = f32::from_bits(m.u32_at(0));
                self.tracker.on_client_pause_command(p1, now);
            }
            MSG_MISSION_COUNT if mission_type(m) == 0 => {
                self.mark_foreign(now);
                self.tracker.on_client_upload_start(now);
                self.upload_capture = Some(Capture::new(m.u16_at(0), now));
            }
            MSG_MISSION_ITEM_INT if mission_type(m) == 0 => {
                self.mark_foreign(now);
                if let Some(cap) = self.upload_capture.as_mut() {
                    cap.put(ItemInt::decode(m), now);
                }
            }
            MSG_MISSION_REQUEST_LIST
            | MSG_MISSION_REQUEST_INT
            | MSG_MISSION_REQUEST
            | MSG_MISSION_ITEM
            | MSG_MISSION_ACK => self.mark_foreign(now),
            _ => {}
        }
    }

    fn check_total(&mut self, mc: MissionCurrent) {
        if mc.state == 0 || mc.total == u16::MAX {
            return;
        }
        let mismatch = self.disagrees_with(mc.total);
        if mismatch && self.last_total != Some(mc.total) {
            self.want_download = true;
        }
        self.last_total = Some(mc.total);
    }

    /// A current seq past the mirror's last item means the FC holds a plan
    /// the mirror has not seen (an upload the router could not see, on
    /// firmware whose MISSION_CURRENT carries no `total`). Asked once per seq.
    fn check_seq(&mut self, seq: u16) {
        if self.mirror.present
            && usize::from(seq) >= self.mirror.items.len()
            && self.last_seq_probe != Some(seq)
        {
            self.last_seq_probe = Some(seq);
            self.want_download = true;
        }
    }
}
