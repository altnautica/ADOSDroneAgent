//! MAVLink v1/v2 frame boundaries and header fields, read without the dialect.
//!
//! Everything here reads only the frame header, so a message id this build's
//! dialect does not know still yields a correct boundary and id. That matters
//! wherever frames are concatenated (a dialect-dependent split would
//! desynchronise a whole batch on the first unknown message) and on the ground
//! station, which forwards frames without pulling the dialect crate in. None of
//! it verifies a checksum; the dialect's `frame_checksum_ok` does that.
//!
//! A v2 frame is `0xFD`, payload length `L`, incompat flags, compat flags,
//! sequence, system id, component id and a 24-bit little-endian message id (10
//! header bytes), then `L` payload bytes, a 2-byte checksum and, when the
//! incompat signed bit is set, a 13-byte signature. A v1 frame is `0xFE`, `L`,
//! sequence, system id, component id and a 1-byte message id (6 header bytes),
//! then `L` payload bytes and a 2-byte checksum.

/// MAVLink v2 start-of-frame magic.
pub const STX_V2: u8 = 0xFD;
/// MAVLink v1 start-of-frame magic.
pub const STX_V1: u8 = 0xFE;
/// The one incompat flag MAVLink 2 defines (`MAVLINK_IFLAG_SIGNED`).
pub const IFLAG_SIGNED: u8 = 0x01;
/// Header length of a v2 frame.
pub const V2_HEADER_LEN: usize = 10;
/// Header length of a v1 frame.
pub const V1_HEADER_LEN: usize = 6;
/// Length of the v2 signature block.
pub const SIGNATURE_LEN: usize = 13;
/// Length of the checksum.
pub const CHECKSUM_LEN: usize = 2;

/// Whether `byte` is a start-of-frame magic of either version.
#[must_use]
pub fn is_stx(byte: u8) -> bool {
    byte == STX_V2 || byte == STX_V1
}

/// Total on-wire length (signature included) of the frame whose head is at
/// `buf[0]`, read from the header alone. `None` when `buf` does not start with
/// a magic byte or holds too few bytes to size the frame; the frame itself may
/// still be incomplete.
#[must_use]
pub fn frame_total_len(buf: &[u8]) -> Option<usize> {
    match *buf.first()? {
        STX_V2 => {
            let payload = usize::from(*buf.get(1)?);
            let signature = if *buf.get(2)? & IFLAG_SIGNED != 0 {
                SIGNATURE_LEN
            } else {
                0
            };
            Some(V2_HEADER_LEN + payload + CHECKSUM_LEN + signature)
        }
        STX_V1 => Some(V1_HEADER_LEN + usize::from(*buf.get(1)?) + CHECKSUM_LEN),
        _ => None,
    }
}

/// Message id in the header of the frame at `frame[0]`, or `None` when the
/// header is not complete or not a frame.
#[must_use]
pub fn msg_id(frame: &[u8]) -> Option<u32> {
    match *frame.first()? {
        STX_V2 if frame.len() >= V2_HEADER_LEN => {
            Some(u32::from_le_bytes([frame[7], frame[8], frame[9], 0]))
        }
        STX_V1 if frame.len() >= V1_HEADER_LEN => Some(u32::from(frame[5])),
        _ => None,
    }
}

/// Source `(system id, component id)` in the header of the frame at
/// `frame[0]`, or `None` when the header is not complete or not a frame.
#[must_use]
pub fn sys_comp(frame: &[u8]) -> Option<(u8, u8)> {
    match *frame.first()? {
        STX_V2 if frame.len() >= V2_HEADER_LEN => Some((frame[5], frame[6])),
        STX_V1 if frame.len() >= V1_HEADER_LEN => Some((frame[3], frame[4])),
        _ => None,
    }
}

/// Whether the frame at `frame[0]` is a v2 frame with the signed incompat bit.
#[must_use]
pub fn is_signed(frame: &[u8]) -> bool {
    frame.len() > 2 && frame[0] == STX_V2 && frame[2] & IFLAG_SIGNED != 0
}

/// Header length of the frame at `frame[0]` by its magic byte.
#[must_use]
pub fn header_len(frame: &[u8]) -> Option<usize> {
    match *frame.first()? {
        STX_V2 => Some(V2_HEADER_LEN),
        STX_V1 => Some(V1_HEADER_LEN),
        _ => None,
    }
}

/// The payload bytes of the frame at `frame[0]` as declared by its header, or
/// `None` when the slice is shorter than header plus payload. MAVLink 2 trims
/// trailing zero bytes, so a field past the end of the payload reads as zero.
#[must_use]
pub fn payload(frame: &[u8]) -> Option<&[u8]> {
    let at = header_len(frame)?;
    let len = usize::from(*frame.get(1)?);
    frame.get(at..at + len)
}

/// `MAV_TYPE_GCS`: a ground station's own HEARTBEAT, never a vehicle.
const MAV_TYPE_GCS: u8 = 6;
/// `MAV_AUTOPILOT_INVALID`: a component that is not a flight controller (a
/// companion computer, a gimbal, the drone agent's own heartbeat).
const MAV_AUTOPILOT_INVALID: u8 = 8;

/// The sender's system id when `frame` is a flight controller's HEARTBEAT.
///
/// Only an autopilot's own HEARTBEAT names the vehicle. The drone's tee also
/// carries frames the FC forwards from other components (a ground station on
/// a telemetry radio, a companion computer), and counting those would give the
/// drone a system id it does not have: commands for it would be refused, and two
/// healthy drones that each carry a local ground station would read as sharing
/// one.
#[must_use]
pub fn autopilot_heartbeat_system_id(frame: &[u8]) -> Option<u8> {
    if msg_id(frame)? != 0 {
        return None;
    }
    let payload = payload(frame)?;
    // A v2 sender trims trailing zero bytes from the payload, so a field past
    // the end reads as zero rather than as a runt.
    let byte = |i: usize| payload.get(i).copied().unwrap_or(0);
    // HEARTBEAT wire order: custom_mode u32, type u8, autopilot u8, ...
    if byte(4) == MAV_TYPE_GCS || byte(5) == MAV_AUTOPILOT_INVALID {
        return None;
    }
    sys_comp(frame).map(|(sys, _)| sys)
}

/// Whole frames from the head of a buffer of back-to-back frames, by header
/// length, without allocating.
///
/// [`Frames::new`] stops at the first byte that does not begin a whole frame
/// and leaves it in [`Frames::rest`], so a caller forwarding a write can pass
/// non-frame bytes through untouched. [`Frames::scanning`] instead skips bytes
/// that are not a start-of-frame magic and stops only at a truncated tail.
#[derive(Debug, Clone)]
pub struct Frames<'a> {
    buf: &'a [u8],
    at: usize,
    scan: bool,
}

impl<'a> Frames<'a> {
    /// Walk whole frames from the head of `buf`, stopping at the first byte
    /// that does not begin one.
    #[must_use]
    pub fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            at: 0,
            scan: false,
        }
    }

    /// Walk whole frames in `buf`, skipping bytes before each start-of-frame
    /// magic.
    #[must_use]
    pub fn scanning(buf: &'a [u8]) -> Self {
        Self {
            buf,
            at: 0,
            scan: true,
        }
    }

    /// Bytes consumed so far: every yielded frame and every skipped byte.
    #[must_use]
    pub fn consumed(&self) -> usize {
        self.at
    }

    /// The bytes not consumed yet.
    #[must_use]
    pub fn rest(&self) -> &'a [u8] {
        &self.buf[self.at..]
    }
}

impl<'a> Iterator for Frames<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        if self.scan {
            let skip = self.buf[self.at..].iter().position(|&b| is_stx(b))?;
            self.at += skip;
        }
        let rest = &self.buf[self.at..];
        let total = frame_total_len(rest).filter(|&n| n <= rest.len())?;
        self.at += total;
        Some(&rest[..total])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2(payload_len: u8, signed: bool, sys: u8, comp: u8, id: u32) -> Vec<u8> {
        let mut f = vec![STX_V2, payload_len, u8::from(signed), 0, 0, sys, comp];
        f.extend_from_slice(&id.to_le_bytes()[..3]);
        f.extend(std::iter::repeat_n(0xAA, usize::from(payload_len)));
        f.extend_from_slice(&[0, 0]);
        if signed {
            f.extend_from_slice(&[0; SIGNATURE_LEN]);
        }
        f
    }

    fn v1(payload_len: u8, sys: u8, comp: u8, id: u8) -> Vec<u8> {
        let mut f = vec![STX_V1, payload_len, 0, sys, comp, id];
        f.extend(std::iter::repeat_n(0xBB, usize::from(payload_len)));
        f.extend_from_slice(&[0, 0]);
        f
    }

    #[test]
    fn total_len_reads_v1_v2_and_the_signature_block() {
        assert_eq!(frame_total_len(&v2(10, false, 1, 1, 0)), Some(22));
        assert_eq!(frame_total_len(&v2(10, true, 1, 1, 0)), Some(35));
        assert_eq!(frame_total_len(&v1(10, 1, 1, 0)), Some(18));
        assert_eq!(frame_total_len(&[STX_V2, 4]), None);
        assert_eq!(frame_total_len(&[STX_V1]), None);
        assert_eq!(frame_total_len(b"\x00junk"), None);
        assert_eq!(frame_total_len(&[]), None);
    }

    #[test]
    fn header_fields_read_both_versions() {
        let f2 = v2(3, true, 7, 190, 0x0A_BC_DE);
        assert_eq!(msg_id(&f2), Some(0x0A_BC_DE));
        assert_eq!(sys_comp(&f2), Some((7, 190)));
        assert!(is_signed(&f2));
        assert_eq!(payload(&f2), Some(&[0xAA; 3][..]));
        let f1 = v1(2, 9, 1, 30);
        assert_eq!(msg_id(&f1), Some(30));
        assert_eq!(sys_comp(&f1), Some((9, 1)));
        assert!(!is_signed(&f1));
        assert_eq!(payload(&f1), Some(&[0xBB; 2][..]));
        assert_eq!(msg_id(&f2[..9]), None);
        assert_eq!(sys_comp(&f1[..5]), None);
        assert_eq!(payload(&f2[..12]), None);
        assert_eq!(msg_id(b"not a frame"), None);
    }

    #[test]
    fn frames_walk_a_batch_and_stop_at_the_first_non_frame() {
        let (a, b) = (v2(4, false, 1, 1, 33), v1(2, 1, 1, 0));
        let mut batch = [a.clone(), b.clone()].concat();
        batch.extend_from_slice(b"tail");
        let mut it = Frames::new(&batch);
        assert_eq!(it.next(), Some(a.as_slice()));
        assert_eq!(it.next(), Some(b.as_slice()));
        assert_eq!(it.next(), None);
        assert_eq!(it.consumed(), a.len() + b.len());
        assert_eq!(it.rest(), b"tail");
    }

    #[test]
    fn frames_leave_a_truncated_tail() {
        let a = v2(4, true, 1, 1, 0);
        let batch = [a.clone(), a[..a.len() - 1].to_vec()].concat();
        let mut it = Frames::new(&batch);
        assert_eq!(it.by_ref().count(), 1);
        assert_eq!(it.rest(), &a[..a.len() - 1]);
        assert_eq!(Frames::new(&[]).count(), 0);
    }

    #[test]
    fn scanning_skips_junk_between_frames() {
        let (a, b) = (v2(1, false, 1, 1, 0), v1(1, 2, 1, 0));
        let batch = [b"xx".to_vec(), a.clone(), b"yyy".to_vec(), b.clone()].concat();
        let got: Vec<_> = Frames::scanning(&batch).collect();
        assert_eq!(got, vec![a.as_slice(), b.as_slice()]);
        assert_eq!(Frames::new(&batch).count(), 0);
    }
}
