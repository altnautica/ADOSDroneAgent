#![doc = include_str!("../README.md")]
#![warn(missing_docs)]

/// Payload capacity of one `GPS_RTCM_DATA` message.
pub const FRAGMENT_LEN: usize = 180;
/// Fragments one message may span (two-bit fragment id).
pub const MAX_FRAGMENTS: usize = 4;
/// Longest message the fragments can carry.
pub const MAX_MESSAGE_LEN: usize = FRAGMENT_LEN * MAX_FRAGMENTS;

/// One `GPS_RTCM_DATA` message body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    /// `GPS_RTCM_DATA.flags`: bit 0 fragmented, bits 1-2 fragment id, bits
    /// 3-7 sequence id. Zero for an unfragmented message.
    pub flags: u8,
    /// Bytes of `data` in use.
    pub len: u8,
    /// Fragment bytes, zero padded to [`FRAGMENT_LEN`].
    pub data: [u8; FRAGMENT_LEN],
}

/// A message too long to carry in four fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLong(
    /// Length of the rejected message in bytes.
    pub usize,
);

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RTCM message of {} bytes exceeds {} bytes",
            self.0, MAX_MESSAGE_LEN
        )
    }
}

impl std::error::Error for TooLong {}

/// The number of `GPS_RTCM_DATA` messages one RTCM message of `len` bytes
/// becomes.
pub fn message_fragments(len: usize) -> Result<usize, TooLong> {
    if len > MAX_MESSAGE_LEN {
        Err(TooLong(len))
    } else if len <= FRAGMENT_LEN {
        Ok(1)
    } else if len.is_multiple_of(FRAGMENT_LEN) && len < MAX_MESSAGE_LEN {
        // Full fragments only: a zero-length one marks the end.
        Ok(len / FRAGMENT_LEN + 1)
    } else {
        Ok(len.div_ceil(FRAGMENT_LEN))
    }
}

/// Splits RTCM messages into `GPS_RTCM_DATA` fragments, owning the 5-bit
/// sequence id.
#[derive(Debug, Default, Clone)]
pub struct Fragmenter {
    seq: u8,
}

impl Fragmenter {
    /// Fragment one message. The sequence id advances only for a message
    /// that is actually fragmented.
    pub fn fragment(&mut self, msg: &[u8]) -> Result<Vec<Fragment>, TooLong> {
        let count = message_fragments(msg.len())?;
        if msg.len() <= FRAGMENT_LEN {
            let mut data = [0u8; FRAGMENT_LEN];
            data[..msg.len()].copy_from_slice(msg);
            return Ok(vec![Fragment {
                flags: 0,
                len: msg.len() as u8,
                data,
            }]);
        }
        let seq = self.seq & 0x1f;
        self.seq = (self.seq + 1) & 0x1f;
        Ok((0..count)
            .map(|id| {
                let start = (id * FRAGMENT_LEN).min(msg.len());
                let chunk = &msg[start..(start + FRAGMENT_LEN).min(msg.len())];
                let mut data = [0u8; FRAGMENT_LEN];
                data[..chunk.len()].copy_from_slice(chunk);
                Fragment {
                    flags: 1 | ((id as u8 & 0x3) << 1) | (seq << 3),
                    len: chunk.len() as u8,
                    data,
                }
            })
            .collect())
    }
}

/// Number of `GPS_RTCM_DATA` messages a byte stream produces after
/// [`split_rtcm3`].
pub fn fragment_count(bytes: &[u8]) -> Result<usize, TooLong> {
    split_rtcm3(bytes)
        .into_iter()
        .map(|m| message_fragments(m.len()))
        .sum()
}

/// RTCM3 preamble byte.
pub const PREAMBLE: u8 = 0xD3;

/// CRC-24Q (polynomial 0x1864CFB, initial value 0), the RTCM3 frame check.
pub fn crc24q(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0;
    for &b in bytes {
        crc ^= (b as u32) << 16;
        for _ in 0..8 {
            crc <<= 1;
            if crc & 0x0100_0000 != 0 {
                crc ^= 0x0186_4CFB;
            }
        }
    }
    crc & 0x00FF_FFFF
}

/// Wrap `payload` (at most 1023 bytes) in an RTCM3 frame: preamble, length,
/// payload, CRC-24Q.
pub fn encode_rtcm3(payload: &[u8]) -> Vec<u8> {
    let len = payload.len().min(0x3FF);
    let mut v = Vec::with_capacity(len + 6);
    v.extend([PREAMBLE, (len >> 8) as u8 & 0x03, len as u8]);
    v.extend_from_slice(&payload[..len]);
    let crc = crc24q(&v);
    v.extend(&crc.to_be_bytes()[1..]);
    v
}

/// What the bytes at the head of a buffer hold, read as one RTCM3 frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Head {
    /// A whole CRC-valid frame of this many bytes, header to CRC inclusive.
    Frame(usize),
    /// A preamble whose frame runs past the end of the buffer; more bytes
    /// may complete it.
    Short,
    /// Not a frame: no preamble, reserved bits set, or a frame that fails its
    /// CRC.
    Invalid,
}

/// Read the head of `bytes` as one RTCM3 frame (`0xD3`, 6 reserved bits,
/// 10-bit length, payload, 24-bit CRC-24Q over everything before it). The
/// reserved bits are zero in every RTCM 3 frame, so a preamble byte followed
/// by set reserved bits is payload noise, not a frame start.
pub fn frame_at(bytes: &[u8]) -> Head {
    if bytes.first() != Some(&PREAMBLE) {
        return Head::Invalid;
    }
    if bytes.get(1).is_some_and(|b| b & 0xFC != 0) {
        return Head::Invalid;
    }
    if bytes.len() < 3 {
        return Head::Short;
    }
    let len = (((bytes[1] & 0x03) as usize) << 8) | bytes[2] as usize;
    let body_end = 3 + len;
    let end = body_end + 3;
    if end > bytes.len() {
        return Head::Short;
    }
    let want = u32::from_be_bytes([0, bytes[body_end], bytes[body_end + 1], bytes[body_end + 2]]);
    if crc24q(&bytes[..body_end]) == want {
        Head::Frame(end)
    } else {
        Head::Invalid
    }
}

/// Scan `bytes` for whole CRC-valid RTCM3 frames (`0xD3`, 6 reserved bits,
/// 10-bit length, payload, 24-bit CRC-24Q), calling `frame` with the range of
/// each in order. Bytes before a preamble are skipped; a preamble whose frame
/// fails its CRC is skipped by one byte so the scan resyncs on the next one.
///
/// A preamble whose claimed span holds the start of another whole CRC-valid
/// frame is abandoned as a stray, whether or not its own frame is complete,
/// and the scan moves on one byte, so the inner frame comes out at once
/// instead of waiting behind a truncated candidate. The one case this
/// resolves differently from the wire is an RTCM3 frame whose payload
/// carries a whole valid RTCM3 frame: the inner frame comes out, not the
/// outer one. Because the rule depends only on bytes already present, a
/// stream cut anywhere yields the frames of the one-shot scan.
///
/// Returns where the incomplete tail starts: the first preamble whose frame
/// runs past the end of `bytes` and whose span holds no whole frame (it may
/// complete with more bytes), else `bytes.len()`. The tail is shorter than
/// one maximum frame (1029 bytes).
fn scan(bytes: &[u8], mut frame: impl FnMut(std::ops::Range<usize>)) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let head = frame_at(&bytes[i..]);
        if head != Head::Invalid && embeds_frame(&bytes[i..]) {
            i += 1;
            continue;
        }
        match head {
            Head::Frame(len) => {
                frame(i..i + len);
                i += len;
            }
            Head::Short => return i,
            Head::Invalid => i += 1,
        }
    }
    bytes.len()
}

/// Whether a whole CRC-valid frame starts inside the claimed span of the
/// candidate frame at `candidate[0]` (or anywhere after its preamble, when
/// the length bytes have not arrived yet).
fn embeds_frame(candidate: &[u8]) -> bool {
    let span = match candidate {
        [_, hi, lo, ..] => 6 + ((((hi & 0x03) as usize) << 8) | *lo as usize),
        _ => candidate.len(),
    };
    let end = span.min(candidate.len());
    (1..end)
        .any(|j| candidate[j] == PREAMBLE && matches!(frame_at(&candidate[j..]), Head::Frame(_)))
}

/// Split one byte buffer into its whole CRC-valid RTCM3 frames (see
/// [`Rtcm3Splitter`] for a stream that arrives in pieces). An incomplete
/// frame at the end is dropped.
pub fn split_rtcm3(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    scan(bytes, |r| out.push(&bytes[r]));
    out
}

/// Splits an RTCM3 byte stream delivered in arbitrary pieces into whole
/// CRC-valid frames, carrying a partial frame over to the next push. The
/// carried tail is bounded by one maximum frame; junk and corrupt frames are
/// skipped with the same resync as [`split_rtcm3`].
#[derive(Debug, Default, Clone)]
pub struct Rtcm3Splitter {
    buf: Vec<u8>,
}

impl Rtcm3Splitter {
    /// Append `bytes` and return every frame completed by them.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let buf = &self.buf;
        let tail = scan(buf, |r| out.push(buf[r].to_vec()));
        self.buf.drain(..tail);
        out
    }

    /// Bytes held for a frame not yet complete.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }
}

#[cfg(test)]
mod tests;
