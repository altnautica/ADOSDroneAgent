//! Who an uplink frame is for.
//!
//! Every frame goes to one drone, over its own hotspot link or with its address
//! on the radio, except the messages meant for everyone
//! ([`FLEET_WIDE_MESSAGES`]). This is stricter
//! than [`crate::routing::table::RouteTable::classify`], which broadcasts
//! whatever it cannot place: that is right for telemetry on its way to screens
//! and wrong for a command on its way to aircraft.

use ados_protocol::mavlink::{msg_id, payload};

/// Messages every drone is meant to take: HEARTBEAT, SYSTEM_TIME, TIMESYNC and
/// GPS_RTCM_DATA. None of them moves an aircraft. They are all the radio's shared
/// MAVLink channel carries to the drones.
const FLEET_WIDE_MESSAGES: [u32; 4] = [HEARTBEAT, 2, 111, 233];

pub(crate) const HEARTBEAT: u32 = 0;

/// Where `target_system` sits in the payload of every message of the dialect that
/// has one, as `(message id, offset)` in message id order. MANUAL_CONTROL (69)
/// names its field `target`.
///
/// The target is read here and not by the typed decoder, which refuses a frame
/// holding an enum value its dialect does not list: a SET_MODE with ArduPilot's
/// usual base mode, or a command with a newer number, would read as a frame that
/// names nobody.
#[rustfmt::skip]
const TARGET_OFFSETS: [(u32, usize); 97] = [
    (4, 12),
    (5, 0),
    (11, 4),
    (20, 2),
    (21, 0),
    (23, 4),
    (37, 4),
    (38, 4),
    (39, 32),
    (40, 2),
    (41, 2),
    (43, 0),
    (44, 2),
    (45, 0),
    (47, 0),
    (48, 12),
    (50, 18),
    (51, 2),
    (54, 24),
    (66, 2),
    (69, 10),
    (70, 16),
    (73, 32),
    (75, 30),
    (76, 30),
    (80, 2),
    (82, 36),
    (84, 50),
    (86, 50),
    (110, 1),
    (117, 4),
    (119, 10),
    (121, 0),
    (122, 0),
    (123, 0),
    (139, 41),
    (151, 6),
    (154, 6),
    (155, 4),
    (156, 0),
    (157, 12),
    (158, 12),
    (160, 8),
    (161, 0),
    (175, 14),
    (176, 0),
    (179, 26),
    (180, 42),
    (183, 0),
    (184, 4),
    (185, 4),
    (186, 0),
    (200, 40),
    (201, 12),
    (214, 6),
    (216, 0),
    (218, 0),
    (243, 52),
    (248, 3),
    (256, 8),
    (258, 0),
    (266, 2),
    (267, 2),
    (268, 2),
    (282, 32),
    (284, 30),
    (285, 38),
    (286, 50),
    (287, 20),
    (288, 20),
    (320, 2),
    (321, 0),
    (323, 0),
    (345, 2),
    (385, 2),
    (386, 4),
    (387, 4),
    (388, 32),
    (400, 4),
    (401, 4),
    (412, 4),
    (413, 4),
    (11000, 4),
    (11002, 4),
    (11004, 8),
    (11033, 16),
    (11035, 4),
    (12900, 0),
    (12901, 30),
    (12902, 4),
    (12903, 0),
    (12904, 28),
    (12905, 0),
    (12915, 0),
    (12919, 16),
    (50004, 8),
    (50005, 4),
];

/// The system id a frame names: `Some(0)` for a broadcast, `None` for a message
/// with no target field or one that is not in the dialect.
pub(crate) fn frame_target_system(frame: &[u8]) -> Option<u8> {
    let id = msg_id(frame)?;
    let i = TARGET_OFFSETS.binary_search_by_key(&id, |(m, _)| *m).ok()?;
    // MAVLink 2 trims trailing zero bytes.
    let target = payload(frame)?.get(TARGET_OFFSETS[i].1);
    Some(target.copied().unwrap_or(0))
}

/// Whether `frame` is of a message meant for every drone.
pub(crate) fn is_fleet_wide(frame: &[u8]) -> bool {
    msg_id(frame).is_some_and(|id| FLEET_WIDE_MESSAGES.contains(&id))
}

/// Where a frame goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Address {
    /// The one drone with this system id.
    System(u8),
    /// Every drone. Carries the message id.
    Fleet(u32),
    /// Nobody in particular, and not a message meant for everyone: a command to
    /// target 0, an untargeted position input, a message this build does not
    /// know. It goes to one drone or to none.
    Unnamed,
}

pub(super) fn address(frame: &[u8]) -> Address {
    match frame_target_system(frame) {
        Some(system) if system != 0 => Address::System(system),
        _ => match msg_id(frame) {
            Some(id) if FLEET_WIDE_MESSAGES.contains(&id) => Address::Fleet(id),
            _ => Address::Unnamed,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::mavlink::ardupilotmega::{
        MavMessage, COMMAND_LONG_DATA, HEARTBEAT_DATA, TIMESYNC_DATA,
    };
    use ados_protocol::mavlink::{
        parse_any, serialize_v2, MavHeader, MavlinkVersion, Message as _,
    };

    fn frame(msg: MavMessage) -> Vec<u8> {
        serialize_v2(MavHeader::default(), &msg).unwrap()
    }

    /// A frame of message `id` around this whole payload.
    fn raw(id: u32, payload: &[u8]) -> Vec<u8> {
        let [a, b, c, _] = id.to_le_bytes();
        let mut f = vec![0xFD, payload.len() as u8, 0, 0, 0, 255, 190, a, b, c];
        f.extend_from_slice(payload);
        f.extend([0, 0]);
        f
    }

    #[test]
    fn the_target_of_every_message_in_the_dialect_that_has_one_is_read() {
        assert!(TARGET_OFFSETS.is_sorted_by(|a, b| a.0 < b.0));
        for id in MavMessage::all_ids() {
            let blank = MavMessage::default_message_from_id(*id).unwrap();
            let mut payload = [0u8; 255];
            let len = blank.ser(MavlinkVersion::V1, &mut payload);
            let payload = &mut payload[..len];
            let row = TARGET_OFFSETS.iter().find(|(m, _)| m == id);
            let Some((_, at)) = row else {
                assert_eq!(blank.target_system_id(), None, "{id} is not in the table");
                assert_eq!(frame_target_system(&raw(*id, payload)), None);
                continue;
            };
            payload[*at] = 7;
            let read = MavMessage::parse(MavlinkVersion::V2, *id, payload).unwrap();
            match read {
                MavMessage::MANUAL_CONTROL(m) => assert_eq!(m.target, 7),
                m => assert_eq!(m.target_system_id(), Some(7), "{id}"),
            }
            // Every other byte is one the decoder may not know.
            let mut odd = vec![0xEE; len];
            odd[*at] = 7;
            assert_eq!(address(&raw(*id, &odd)), Address::System(7), "{id}");
        }
    }

    #[test]
    fn a_command_number_outside_the_dialect_still_names_its_drone() {
        let mut f = frame(MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            target_system: 3,
            ..Default::default()
        }));
        // The command field: header (10) + seven floats.
        f[38..40].copy_from_slice(&65_000u16.to_le_bytes());
        assert!(parse_any(&f).is_err(), "the decoder refuses it");
        assert_eq!(address(&f), Address::System(3));
    }

    #[test]
    fn only_harmless_untargeted_messages_are_for_everyone() {
        let hb = frame(MavMessage::HEARTBEAT(HEARTBEAT_DATA::default()));
        assert_eq!(address(&hb), Address::Fleet(HEARTBEAT));
        let sync = frame(MavMessage::TIMESYNC(TIMESYNC_DATA::default()));
        assert_eq!(address(&sync), Address::Fleet(111));
        let everyone = frame(MavMessage::COMMAND_LONG(COMMAND_LONG_DATA::default()));
        assert_eq!(address(&everyone), Address::Unnamed);
        let odometry = frame(MavMessage::ODOMETRY(Default::default()));
        assert_eq!(address(&odometry), Address::Unnamed);
    }
}
