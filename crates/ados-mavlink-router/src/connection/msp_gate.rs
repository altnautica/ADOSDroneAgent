//! Keeps MAVLink off the wire to a flight controller that speaks MSP.
//!
//! Betaflight and iNav read a byte outside an MSP frame as a console command
//! while disarmed: `#` opens the CLI and one byte value reboots into the
//! bootloader. A MAVLink frame carries such bytes by chance (its sequence byte
//! counts through all of them), so none may reach these boards. Every write
//! toward one passes through [`MspGate`], which follows the outbound stream as
//! the board does: MSP frames and console text pass unchanged, MAVLink frames
//! are removed.
//!
//! Outside an MSP frame a MAVLink start byte is unambiguous: it is not valid in
//! the console's text. Inside an MSP payload it is data and passes.

use ados_protocol::mavlink::{
    frame_checksum_ok, frame_total_len, header_len, is_stx, msg_id, IFLAG_SIGNED, STX_V2,
};

use super::framing::msg_id_known;

/// Where the outbound stream stands between two writes.
#[derive(Debug, Default)]
pub(crate) struct MspGate {
    /// Bytes still to come of the MSP frame being written.
    pass: usize,
    /// Bytes still to come of the MAVLink frame being removed.
    skip: usize,
    /// The start of a MAVLink header the last write cut off.
    held: Vec<u8>,
}

/// What a MAVLink start byte outside an MSP frame begins.
enum Candidate {
    /// A MAVLink frame of this length.
    Frame(usize),
    /// A header cut off by the end of the write.
    Partial,
    /// Not a MAVLink frame.
    No,
}

impl MspGate {
    /// The bytes of `data` that may be written to the flight controller.
    pub(crate) fn admit(&mut self, data: &[u8]) -> Vec<u8> {
        // A new MSP request ends whatever MAVLink frame an earlier write left
        // unfinished.
        if self.pass == 0 && begins_msp_request(data) {
            self.skip = 0;
            self.held.clear();
        }
        let mut input = std::mem::take(&mut self.held);
        input.extend_from_slice(data);
        let mut out = Vec::with_capacity(input.len());
        let mut rest = input.as_slice();
        while let Some(&first) = rest.first() {
            if self.skip > 0 {
                let n = self.skip.min(rest.len());
                self.skip -= n;
                rest = &rest[n..];
                continue;
            }
            if self.pass > 0 {
                let n = self.pass.min(rest.len());
                self.pass -= n;
                out.extend_from_slice(&rest[..n]);
                rest = &rest[n..];
                continue;
            }
            if is_stx(first) {
                match mavlink_candidate(rest) {
                    Candidate::Frame(n) => {
                        self.skip = n;
                        continue;
                    }
                    Candidate::Partial => {
                        self.held = rest.to_vec();
                        break;
                    }
                    Candidate::No => {}
                }
            }
            self.pass = msp_frame_len(rest).unwrap_or(1);
        }
        out
    }
}

/// Judge the MAVLink start byte at `rest[0]`. A whole frame of a known message
/// must have a valid checksum; one the checksum cannot settle (an unknown
/// message, or a frame the write cut off) is taken as MAVLink on its header.
fn mavlink_candidate(rest: &[u8]) -> Candidate {
    let (Some(header), Some(total)) = (header_len(rest), frame_total_len(rest)) else {
        return Candidate::Partial;
    };
    if rest.len() < header {
        return Candidate::Partial;
    }
    if rest[0] == STX_V2 && rest[2] & !IFLAG_SIGNED != 0 {
        return Candidate::No;
    }
    match rest.get(..total) {
        Some(frame) if msg_id(frame).is_some_and(msg_id_known) && !frame_checksum_ok(frame) => {
            Candidate::No
        }
        _ => Candidate::Frame(total),
    }
}

/// Whether `data` begins with an MSP request header.
fn begins_msp_request(data: &[u8]) -> bool {
    matches!(data, [b'$', b'M' | b'X', b'<', ..])
}

/// The length of the MSP frame that starts at `rest[0]`, `None` when none does
/// or its size field has not arrived.
fn msp_frame_len(rest: &[u8]) -> Option<usize> {
    let size16 = |at: usize| {
        Some(usize::from(u16::from_le_bytes([
            *rest.get(at)?,
            *rest.get(at + 1)?,
        ])))
    };
    match rest {
        // v2: flag, command (2), size (2), payload, checksum.
        [b'$', b'X', b'<' | b'>' | b'!', ..] => Some(3 + 5 + size16(6)? + 1),
        // v1 jumbo: 255, command, size (2), payload, checksum.
        [b'$', b'M', b'<' | b'>' | b'!', 255, ..] => Some(3 + 4 + size16(5)? + 1),
        // v1: size, command, payload, checksum.
        [b'$', b'M', b'<' | b'>' | b'!', size, ..] => Some(3 + 2 + usize::from(*size) + 1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::mavlink::ardupilotmega::{MavMessage, PARAM_REQUEST_LIST_DATA};
    use ados_protocol::mavlink::{serialize_v1, serialize_v2, MavHeader};

    fn mav(sequence: u8) -> (MavHeader, MavMessage) {
        (
            MavHeader {
                system_id: 255,
                component_id: 190,
                sequence,
            },
            MavMessage::PARAM_REQUEST_LIST(PARAM_REQUEST_LIST_DATA {
                target_system: 1,
                target_component: 1,
            }),
        )
    }

    fn v2(sequence: u8) -> Vec<u8> {
        let (h, m) = mav(sequence);
        serialize_v2(h, &m).unwrap()
    }

    fn msp_v1(cmd: u8, payload: &[u8]) -> Vec<u8> {
        let mut f = vec![b'$', b'M', b'<', payload.len() as u8, cmd];
        f.extend_from_slice(payload);
        f.push(payload.iter().fold(payload.len() as u8 ^ cmd, |c, b| c ^ b));
        f
    }

    #[test]
    fn mavlink_frames_are_removed_around_msp_and_console_text() {
        let (h, m) = mav(b'#');
        let msp = msp_v1(150, &[]);
        let cli = b"#\r\nstatus\r\n".to_vec();
        let mut wire = v2(b'#');
        wire.extend(&msp);
        wire.extend(serialize_v1(h, &m).unwrap());
        wire.extend(&cli);
        wire.extend(v2(2));
        assert_eq!(MspGate::default().admit(&wire), [msp, cli].concat());
    }

    #[test]
    fn a_mavlink_frame_cut_at_any_byte_leaks_nothing() {
        let frame = v2(b'#');
        for cut in 1..frame.len() {
            let mut gate = MspGate::default();
            assert!(gate.admit(&frame[..cut]).is_empty(), "cut {cut}");
            assert!(gate.admit(&frame[cut..]).is_empty(), "cut {cut}");
            let msp = msp_v1(101, &[]);
            assert_eq!(gate.admit(&msp), msp, "cut {cut}");
        }
    }

    #[test]
    fn an_abandoned_mavlink_frame_does_not_eat_the_next_msp_request() {
        for cut in [2, 11] {
            let mut gate = MspGate::default();
            assert!(gate.admit(&v2(0)[..cut]).is_empty());
            let msp = msp_v1(101, &[]);
            assert_eq!(gate.admit(&msp), msp);
        }
    }

    #[test]
    fn a_mavlink_start_byte_inside_an_msp_payload_passes() {
        let payload = [0xFD, 0x05, 0x00, 0xFE, 0x01];
        let v1 = msp_v1(200, &payload);
        assert_eq!(MspGate::default().admit(&v1), v1);
        let mut v2_msp = vec![b'$', b'X', b'<', 0, 0x01, 0x20, 5, 0];
        v2_msp.extend_from_slice(&payload);
        v2_msp.push(0x77);
        assert_eq!(MspGate::default().admit(&v2_msp), v2_msp);
        let mut jumbo = vec![b'$', b'M', b'<', 255, 200, 44, 1];
        jumbo.extend(std::iter::repeat_n(0xFE, 300));
        jumbo.push(0x11);
        assert_eq!(MspGate::default().admit(&jumbo), jumbo);
        // The payload may arrive in a later write.
        let mut gate = MspGate::default();
        let mut got = gate.admit(&v1[..6]);
        got.extend(gate.admit(&v1[6..]));
        assert_eq!(got, v1);
    }
}
