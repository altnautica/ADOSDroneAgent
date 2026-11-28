//! H.264 SEI reader for the markers the tap looks for: the ADOS latency SEI
//! the in-process injector ([`crate::sei`]) stamps, and the frame identity a
//! World Engine camera puts on every simulated frame.

use crate::sei::ADOS_LATENCY_SEI_UUID;

/// The World Engine frame identity SEI UUID (`WE_SEI_UUID` in the vision
/// engine's SEI module, `WEENGINE` then `80..01`).
pub const WE_FRAME_SEI_UUID: [u8; 16] = [
    0x57, 0x45, 0x45, 0x4e, 0x47, 0x49, 0x4e, 0x45, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
];

/// NAL unit type of an SEI.
const NAL_SEI: u8 = 6;
/// SEI payload type `user_data_unregistered`.
const USER_DATA_UNREGISTERED: usize = 5;

/// `(nal_type, payload)` of every NAL unit in an Annex-B stream, or of an AVC
/// (length-prefixed) stream when no start code is present. Lenient: a
/// malformed buffer yields what parsed before the damage, never a panic.
pub fn nal_units(stream: &[u8]) -> Vec<(u8, &[u8])> {
    let n = stream.len();
    let mut out = Vec::new();
    if n < 4 {
        return out;
    }
    // (payload start, start-code start) of every start code.
    let mut positions: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 2 < n {
        if stream[i] == 0 && stream[i + 1] == 0 {
            if stream[i + 2] == 1 {
                positions.push((i + 3, i));
                i += 3;
                continue;
            }
            if i + 3 < n && stream[i + 2] == 0 && stream[i + 3] == 1 {
                positions.push((i + 4, i));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    if !positions.is_empty() {
        for (idx, &(start, _)) in positions.iter().enumerate() {
            // A NAL ends where the NEXT START CODE BEGINS: deriving it from
            // the next payload start assumes the 4-byte form and cuts one byte
            // off whenever the next start code is the 3-byte form.
            let mut end = positions.get(idx + 1).map_or(n, |p| p.1);
            // Trim Annex-B trailing_zero_8bits. Safe only because `end` is
            // exact: an rbsp ends on its stop bit, never on a zero byte.
            while end > start && stream[end - 1] == 0 {
                end -= 1;
            }
            if end <= start {
                continue;
            }
            out.push((stream[start] & 0x1F, &stream[start + 1..end]));
        }
        return out;
    }
    let mut i = 0;
    while i + 4 <= n {
        let len =
            u32::from_be_bytes([stream[i], stream[i + 1], stream[i + 2], stream[i + 3]]) as usize;
        i += 4;
        if len == 0 || i + len > n {
            break;
        }
        out.push((stream[i] & 0x1F, &stream[i + 1..i + len]));
        i += len;
    }
    out
}

/// Strip H.264 emulation-prevention bytes: drop the `03` of every `00 00 03`
/// and resume at the byte after it (H.264 7.3.1), the exact inverse of the
/// injector's escaping.
pub fn remove_emulation_prevention(ebsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ebsp.len());
    let mut i = 0;
    while i < ebsp.len() {
        if i + 2 < ebsp.len() && ebsp[i] == 0 && ebsp[i + 1] == 0 && ebsp[i + 2] == 3 {
            out.extend_from_slice(&[0, 0]);
            i += 3;
        } else {
            out.push(ebsp[i]);
            i += 1;
        }
    }
    out
}

/// `(uuid, body)` of every `user_data_unregistered` SEI message in `stream`,
/// in stream order.
fn user_data(stream: &[u8]) -> Vec<([u8; 16], Vec<u8>)> {
    let mut out = Vec::new();
    for (nal_type, raw) in nal_units(stream) {
        if nal_type != NAL_SEI || raw.is_empty() {
            continue;
        }
        let p = remove_emulation_prevention(raw);
        let mut idx = 0;
        // ff-extended value at `idx`, or `None` when the payload ends first.
        let read_value = |idx: &mut usize| -> Option<usize> {
            let mut v = 0usize;
            while *idx < p.len() && p[*idx] == 0xFF {
                v += 0xFF;
                *idx += 1;
            }
            let last = *p.get(*idx)?;
            *idx += 1;
            Some(v + usize::from(last))
        };
        while idx < p.len() {
            let Some(ptype) = read_value(&mut idx) else {
                break;
            };
            let Some(size) = read_value(&mut idx) else {
                break;
            };
            if idx + size > p.len() {
                break;
            }
            let data = &p[idx..idx + size];
            idx += size;
            if ptype == USER_DATA_UNREGISTERED && data.len() >= 16 {
                let mut uuid = [0u8; 16];
                uuid.copy_from_slice(&data[..16]);
                out.push((uuid, data[16..].to_vec()));
            }
        }
    }
    out
}

/// The wall-clock nanoseconds the first ADOS latency SEI in `stream` carries
/// (big-endian after the UUID), or `None` without one.
pub fn parse_sei_latency_ns(stream: &[u8]) -> Option<u64> {
    user_data(stream)
        .into_iter()
        .find(|(uuid, body)| *uuid == ADOS_LATENCY_SEI_UUID && body.len() >= 8)
        .map(|(_, body)| u64::from_be_bytes(body[..8].try_into().unwrap_or_default()))
}

/// A simulated camera frame's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeFrameId {
    pub seq: u64,
    pub sim_time_ns: u64,
    pub cam: u32,
}

/// The newest World Engine frame identity in `stream`: 24 bytes little-endian
/// after the UUID (`seq` u64, `sim_time_ns` u64, `cam` u32, reserved u32).
/// `None` for a real camera's stream.
pub fn parse_we_frame_id(stream: &[u8]) -> Option<WeFrameId> {
    user_data(stream)
        .into_iter()
        .rev()
        .find(|(uuid, body)| *uuid == WE_FRAME_SEI_UUID && body.len() >= 24)
        .map(|(_, b)| WeFrameId {
            seq: u64::from_le_bytes(b[0..8].try_into().unwrap_or_default()),
            sim_time_ns: u64::from_le_bytes(b[8..16].try_into().unwrap_or_default()),
            cam: u32::from_le_bytes(b[16..20].try_into().unwrap_or_default()),
        })
}
