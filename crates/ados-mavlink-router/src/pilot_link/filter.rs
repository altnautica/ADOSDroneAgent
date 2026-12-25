//! The client-frame filter while the pilot owns motion: stick and override
//! frames dropped, gotos placed in the FC's local frame and redirected to the
//! pilot.

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavFrame, MavMessage};
use ados_protocol::mavlink::{msg_id, payload, sys_comp, Frames};

use super::{VehicleRef, MSG_MANUAL_CONTROL, MSG_RC_CHANNELS_OVERRIDE};

/// What happens to one client frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Pass,
    Drop,
    Goto([f32; 3], Option<f32>),
}

const POS_IGNORE: u16 = 0b111;
const YAW_IGNORE: u16 = 1 << 10;

/// Classify one decoded client frame while the pilot owns motion.
pub fn classify(msg_id: u32, msg: Option<&MavMessage>, at: &VehicleRef) -> Verdict {
    if msg_id == MSG_MANUAL_CONTROL || msg_id == MSG_RC_CHANNELS_OVERRIDE {
        return Verdict::Drop;
    }
    let target = match msg {
        // COMMAND_LONG carries no frame; ArduPilot reads its altitude as
        // above home.
        Some(MavMessage::COMMAND_LONG(c)) if c.command == MavCmd::MAV_CMD_DO_REPOSITION => at
            .global_target(
                MavFrame::MAV_FRAME_GLOBAL_RELATIVE_ALT,
                [c.param5, c.param6, c.param7].map(f64::from),
                yaw_param(c.param4),
            ),
        Some(MavMessage::COMMAND_INT(c)) if c.command == MavCmd::MAV_CMD_DO_REPOSITION => at
            .global_target(
                c.frame,
                [f64::from(c.x) / 1e7, f64::from(c.y) / 1e7, f64::from(c.z)],
                yaw_param(c.param4),
            ),
        Some(MavMessage::SET_POSITION_TARGET_LOCAL_NED(s)) => {
            let mask = s.type_mask.bits();
            if mask & POS_IGNORE != 0 {
                return Verdict::Drop;
            }
            let yaw = (mask & YAW_IGNORE == 0).then_some(s.yaw);
            at.local_target(s.coordinate_frame, [s.x, s.y, s.z], yaw)
        }
        Some(MavMessage::SET_POSITION_TARGET_GLOBAL_INT(s)) => {
            let mask = s.type_mask.bits();
            if mask & POS_IGNORE != 0 {
                return Verdict::Drop;
            }
            at.global_target(
                s.coordinate_frame,
                [
                    f64::from(s.lat_int) / 1e7,
                    f64::from(s.lon_int) / 1e7,
                    f64::from(s.alt),
                ],
                (mask & YAW_IGNORE == 0).then_some(s.yaw),
            )
        }
        // A position target the decoder refuses names a frame or a mask bit
        // the dialect does not have: it cannot be placed.
        None if matches!(
            msg_id,
            MSG_SET_POSITION_TARGET_LOCAL_NED | MSG_SET_POSITION_TARGET_GLOBAL_INT
        ) =>
        {
            None
        }
        _ => return Verdict::Pass,
    };
    target.map_or(Verdict::Drop, |(p, yaw)| Verdict::Goto(p, yaw))
}

pub(super) fn yaw_param(p4: f32) -> Option<f32> {
    p4.is_finite().then(|| p4.to_radians())
}

/// A redirected goto: local NED and optional yaw (radians).
pub type Redirect = ([f32; 3], Option<f32>);

/// A client `DO_REPOSITION` the filter took off the FC stream. The FC never
/// sees it, so the router owes its sender the `COMMAND_ACK`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reposition {
    /// The sender's system and component id.
    pub sys: u8,
    pub comp: u8,
    /// Sent to the pilot as a goto; `false` when the target could not be
    /// placed (no fresh position, a frame that is not supported, or not a
    /// finite point) and it was dropped.
    pub redirected: bool,
}

/// What [`filter`] made of one client write.
#[derive(Debug, Default, PartialEq)]
pub struct Filtered {
    /// The bytes to forward to the FC.
    pub kept: Vec<u8>,
    /// The gotos to send the pilot.
    pub gotos: Vec<Redirect>,
    /// The motion frames dropped.
    pub dropped: u64,
    /// The repositions to answer.
    pub repositions: Vec<Reposition>,
}

/// Filter a client write: the bytes to forward, and the gotos to redirect.
/// Bytes that are not whole frames pass through untouched.
pub fn filter(data: &[u8], at: &VehicleRef) -> Filtered {
    let mut out = Filtered {
        kept: Vec::with_capacity(data.len()),
        ..Filtered::default()
    };
    let mut frames = Frames::new(data);
    for frame in frames.by_ref() {
        let decoded = ados_protocol::mavlink::parse_any(frame).ok();
        let msg = decoded.as_ref().map(|(_, m)| m);
        // A whole frame always carries its header, so the ids are present.
        let id = msg_id(frame).unwrap_or(u32::MAX);
        let reposition = is_reposition(id, frame);
        let verdict = match msg {
            // The decoder refuses a reposition in a frame the dialect does
            // not have.
            None if reposition => Verdict::Drop,
            _ => classify(id, msg, at),
        };
        if reposition {
            let (sys, comp) = sys_comp(frame).unwrap_or_default();
            out.repositions.push(Reposition {
                sys,
                comp,
                redirected: matches!(verdict, Verdict::Goto(..)),
            });
        }
        match verdict {
            Verdict::Pass => out.kept.extend_from_slice(frame),
            Verdict::Drop => out.dropped += 1,
            Verdict::Goto(p, yaw) => out.gotos.push((p, yaw)),
        }
    }
    out.kept.extend_from_slice(frames.rest());
    out
}

/// Whether a whole frame is a `DO_REPOSITION`, read from the payload bytes:
/// COMMAND_LONG and COMMAND_INT both keep `command` after seven 4-byte fields.
fn is_reposition(id: u32, frame: &[u8]) -> bool {
    if !matches!(id, MSG_COMMAND_LONG | MSG_COMMAND_INT) {
        return false;
    }
    // MAVLink 2 trims trailing zero bytes.
    let b = |k: usize| payload(frame).and_then(|p| p.get(k)).copied().unwrap_or(0);
    u32::from(u16::from_le_bytes([b(28), b(29)])) == MavCmd::MAV_CMD_DO_REPOSITION as u32
}

/// A client's mode command toward the flight controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeCommand {
    /// `SET_MODE` or `DO_SET_MODE` with this custom mode.
    Custom(u32),
    /// `NAV_RETURN_TO_LAUNCH`.
    Rtl,
    /// `NAV_LAND`.
    Land,
}

const MSG_SET_MODE: u32 = 11;
const MSG_COMMAND_INT: u32 = 75;
const MSG_COMMAND_LONG: u32 = 76;
const MSG_SET_POSITION_TARGET_LOCAL_NED: u32 = 84;
const MSG_SET_POSITION_TARGET_GLOBAL_INT: u32 = 86;
/// `MAV_MODE_FLAG_CUSTOM_MODE_ENABLED`: without it ArduPilot ignores the
/// custom mode.
const CUSTOM_MODE_ENABLED: u32 = 1;

/// Call `f` for every mode command in a client write. Only `SET_MODE` and
/// `COMMAND_LONG` / `COMMAND_INT` frames are decoded.
pub fn mode_commands(data: &[u8], mut f: impl FnMut(ModeCommand)) {
    for frame in Frames::new(data) {
        let cmd = match msg_id(frame) {
            Some(MSG_SET_MODE) => set_mode(frame),
            Some(MSG_COMMAND_LONG | MSG_COMMAND_INT) => ados_protocol::mavlink::parse_any(frame)
                .ok()
                .and_then(|(_, m)| command_mode(&m)),
            _ => None,
        };
        if let Some(c) = cmd {
            f(c);
        }
    }
}

/// `SET_MODE` read from the payload bytes: its `base_mode` is typed as the
/// `MAV_MODE` enum, which the custom-mode flag a ground station sends (1, or
/// 129 armed) is not a value of, so the decoder refuses it.
fn set_mode(frame: &[u8]) -> Option<ModeCommand> {
    let payload = payload(frame)?;
    // MAVLink 2 trims trailing zero bytes.
    let b = |k: usize| payload.get(k).copied().unwrap_or(0);
    let custom = u32::from_le_bytes([b(0), b(1), b(2), b(3)]);
    (u32::from(b(5)) & CUSTOM_MODE_ENABLED != 0).then_some(ModeCommand::Custom(custom))
}

fn command_mode(m: &MavMessage) -> Option<ModeCommand> {
    let (command, p1, p2) = match m {
        MavMessage::COMMAND_LONG(c) => (c.command, c.param1, c.param2),
        MavMessage::COMMAND_INT(c) => (c.command, c.param1, c.param2),
        _ => return None,
    };
    match command {
        MavCmd::MAV_CMD_DO_SET_MODE => {
            let custom = p1.is_finite()
                && p2.is_finite()
                && p2 >= 0.0
                && (p1 as u32) & CUSTOM_MODE_ENABLED != 0;
            custom.then_some(ModeCommand::Custom(p2 as u32))
        }
        MavCmd::MAV_CMD_NAV_RETURN_TO_LAUNCH => Some(ModeCommand::Rtl),
        MavCmd::MAV_CMD_NAV_LAND => Some(ModeCommand::Land),
        _ => None,
    }
}
