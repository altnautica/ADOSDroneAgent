//! 802.11 framing and link addressing.
//!
//! Every frame starts with a 24-byte header: frame-control byte (data or RTS
//! type), flags `0x01`, zero duration, broadcast receiver address, then
//! addresses 2 and 3 both set to `'W' 'B'` followed by the big-endian channel
//! id, and the sequence-control field. Receivers select frames by address 2.

use sha1::{Digest, Sha1};

use crate::wire::IEEE80211_HEADER_LEN;

const MAC_PREFIX: [u8; 2] = [0x57, 0x42];
const ADDR2_PREFIX_OFF: usize = 10;
const ADDR2_CHANNEL_OFF: usize = 12;

/// 802.11 frame type used for injected frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameType {
    #[default]
    Data,
    Rts,
}

impl FrameType {
    /// Frame-control byte written at offset 0.
    pub fn type_byte(self) -> u8 {
        match self {
            FrameType::Data => 0x08,
            FrameType::Rts => 0xb4,
        }
    }
}

/// Channel id of one plane: the 24-bit link id shifted over the radio port.
pub fn channel_id(link_id: u32, radio_port: u8) -> u32 {
    ((link_id & 0x00ff_ffff) << 8) | u32::from(radio_port)
}

/// Link id of a named link domain: the first three bytes of the SHA-1 digest of
/// its UTF-8 name, big-endian.
pub fn hash_link_domain(domain: &str) -> u32 {
    let digest = Sha1::digest(domain.as_bytes());
    u32::from_be_bytes([0, digest[0], digest[1], digest[2]])
}

/// Appends a 24-byte header. `seq` is the raw sequence-control value
/// (sequence number in the upper 12 bits).
pub fn write_header(out: &mut Vec<u8>, frame_type: FrameType, channel_id: u32, seq: u16) {
    let ch = channel_id.to_be_bytes();
    let start = out.len();
    out.extend_from_slice(&[frame_type.type_byte(), 0x01, 0x00, 0x00]);
    out.extend_from_slice(&[0xff; 6]);
    for _ in 0..2 {
        out.extend_from_slice(&MAC_PREFIX);
        out.extend_from_slice(&ch);
    }
    out.extend_from_slice(&seq.to_le_bytes());
    debug_assert_eq!(out.len() - start, IEEE80211_HEADER_LEN);
}

/// Channel id carried in address 2, or `None` when the frame is shorter than
/// a header or address 2 lacks the `'W' 'B'` prefix.
pub fn channel_id_of(mpdu: &[u8]) -> Option<u32> {
    if mpdu.len() < IEEE80211_HEADER_LEN || mpdu[ADDR2_PREFIX_OFF..ADDR2_CHANNEL_OFF] != MAC_PREFIX
    {
        return None;
    }
    let ch = &mpdu[ADDR2_CHANNEL_OFF..ADDR2_CHANNEL_OFF + 4];
    Some(u32::from_be_bytes([ch[0], ch[1], ch[2], ch[3]]))
}

/// The wfb packet of a frame addressed to `channel_id`, or `None` for frames
/// of other channels and frames with nothing after the header.
pub fn wfb_payload(mpdu: &[u8], channel_id: u32) -> Option<&[u8]> {
    (mpdu.len() > IEEE80211_HEADER_LEN && channel_id_of(mpdu) == Some(channel_id))
        .then(|| &mpdu[IEEE80211_HEADER_LEN..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_layout_matches_the_wire() {
        let mut out = Vec::new();
        write_header(&mut out, FrameType::Rts, channel_id(0x0a0b0c, 0x7f), 0x1230);
        assert_eq!(
            out,
            [
                0xb4, 0x01, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x57, 0x42, 0x0a, 0x0b,
                0x0c, 0x7f, 0x57, 0x42, 0x0a, 0x0b, 0x0c, 0x7f, 0x30, 0x12
            ]
        );
        // Address 3 repeats address 2.
        assert_eq!(out[16..22], out[10..16]);
        assert_eq!(channel_id_of(&out), Some(0x0a0b0c7f));
    }

    #[test]
    fn link_id_is_masked_to_24_bits() {
        assert_eq!(channel_id(0x1234_5678, 2), 0x3456_7802);
    }

    #[test]
    fn payload_requires_matching_channel_and_body() {
        let mut frame = Vec::new();
        write_header(&mut frame, FrameType::Data, 0x0102_0300, 0);
        assert_eq!(wfb_payload(&frame, 0x0102_0300), None);
        frame.push(0x01);
        assert_eq!(wfb_payload(&frame, 0x0102_0300), Some(&[0x01][..]));
        assert_eq!(wfb_payload(&frame, 0x0102_0301), None);
        frame[10] = 0x00;
        assert_eq!(channel_id_of(&frame), None);
    }
}
