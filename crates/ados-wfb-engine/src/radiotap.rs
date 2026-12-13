//! Radiotap headers: the transmit header placed before an injected frame, and
//! the receive fields the link uses (per-antenna signal, channel, MCS, width,
//! FCS flags, and the TX-flags marker of self-injected frames).

use crate::tx::RateSel;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RadiotapError {
    #[error("unsupported channel width {width_mhz} MHz (vht: {vht})")]
    UnsupportedWidth { vht: bool, width_mhz: u8 },
    #[error("malformed radiotap header")]
    Malformed,
}

/// MCS field "known" bits: bandwidth, MCS, guard interval, FEC type, STBC.
const MCS_KNOWN: u8 = 0x01 | 0x02 | 0x04 | 0x10 | 0x20;
const MCS_SGI: u8 = 0x04;
const MCS_LDPC: u8 = 0x10;
const MCS_STBC_1: u8 = 1 << 5;
const VHT_FLAG_STBC: u8 = 0x01;
const VHT_FLAG_SGI: u8 = 0x04;
const VHT_CODING_LDPC: u8 = 0x01;
/// VHT rates are sent with one spatial stream.
const VHT_NSS: u8 = 1;

/// Transmit radiotap header for `rate`: present flags TX_FLAGS (no-ack) plus
/// MCS (13 bytes) for HT, or plus VHT (22 bytes) for VHT.
pub fn tx_header(rate: &RateSel) -> Result<Vec<u8>, RadiotapError> {
    let unsupported = RadiotapError::UnsupportedWidth {
        vht: rate.vht,
        width_mhz: rate.width_mhz,
    };
    if !rate.vht {
        let mut flags = match rate.width_mhz {
            10 | 20 => 0,
            40 => 1,
            _ => return Err(unsupported),
        };
        if rate.sgi {
            flags |= MCS_SGI;
        }
        if rate.stbc {
            flags |= MCS_STBC_1;
        }
        if rate.ldpc {
            flags |= MCS_LDPC;
        }
        return Ok(vec![
            0x00, 0x00, 0x0d, 0x00, 0x00, 0x80, 0x08, 0x00, 0x08, 0x00, MCS_KNOWN, flags, rate.mcs,
        ]);
    }
    let bw = match rate.width_mhz {
        10 | 20 => 0x00,
        40 => 0x01,
        80 => 0x04,
        160 => 0x0b,
        _ => return Err(unsupported),
    };
    let mut flags = 0;
    if rate.sgi {
        flags |= VHT_FLAG_SGI;
    }
    if rate.stbc {
        flags |= VHT_FLAG_STBC;
    }
    let coding = if rate.ldpc { VHT_CODING_LDPC } else { 0 };
    let mcs_nss = ((rate.mcs << 4) & 0xf0) | (VHT_NSS & 0x0f);
    Ok(vec![
        0x00, 0x00, 0x16, 0x00, 0x00, 0x80, 0x20, 0x00, 0x08, 0x00, 0x45, 0x00, flags, bw, mcs_nss,
        0x00, 0x00, 0x00, coding, 0x00, 0x00, 0x00,
    ])
}

/// Antenna slots tracked per frame.
pub const RX_ANT_MAX: usize = 4;
const FLAG_FCS: u8 = 0x10;
const FLAG_BAD_FCS: u8 = 0x40;

/// Receive fields of one captured frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxRadiotap {
    /// Radiotap header length; the MPDU starts here.
    pub len: usize,
    pub flags: u8,
    pub freq_mhz: u16,
    pub mcs_index: u8,
    pub bandwidth_mhz: u8,
    /// Antenna index per slot, `0xff` when unused.
    pub antenna: [u8; RX_ANT_MAX],
    /// Signal per slot, `i8::MIN` when unreported.
    pub rssi_dbm: [i8; RX_ANT_MAX],
    /// Noise per slot, `i8::MAX` when unreported.
    pub noise_dbm: [i8; RX_ANT_MAX],
    /// The frame was injected by this host.
    pub self_injected: bool,
}

impl RxRadiotap {
    /// The MPDU of `frame` without FCS, or `None` for self-injected frames,
    /// frames flagged with a bad FCS, and frames too short to hold one.
    pub fn mpdu<'a>(&self, frame: &'a [u8]) -> Option<&'a [u8]> {
        if self.self_injected || self.flags & FLAG_BAD_FCS != 0 {
            return None;
        }
        let fcs = if self.flags & FLAG_FCS != 0 { 4 } else { 0 };
        let end = frame.len().checked_sub(fcs)?;
        frame.get(self.len..end)
    }
}

/// Alignment and size of radiotap fields 0..=22; alignment 0 marks the
/// unassigned index 18.
const FIELDS: [(usize, usize); 23] = [
    (8, 8),  // TSFT
    (1, 1),  // FLAGS
    (1, 1),  // RATE
    (2, 4),  // CHANNEL
    (2, 2),  // FHSS
    (1, 1),  // DBM_ANTSIGNAL
    (1, 1),  // DBM_ANTNOISE
    (2, 2),  // LOCK_QUALITY
    (2, 2),  // TX_ATTENUATION
    (2, 2),  // DB_TX_ATTENUATION
    (1, 1),  // DBM_TX_POWER
    (1, 1),  // ANTENNA
    (1, 1),  // DB_ANTSIGNAL
    (1, 1),  // DB_ANTNOISE
    (2, 2),  // RX_FLAGS
    (2, 2),  // TX_FLAGS
    (1, 1),  // RTS_RETRIES
    (1, 1),  // DATA_RETRIES
    (0, 0),  // unassigned
    (1, 3),  // MCS
    (4, 8),  // AMPDU_STATUS
    (2, 12), // VHT
    (8, 12), // TIMESTAMP
];
const BIT_RADIOTAP_NS: u32 = 29;
const BIT_VENDOR_NS: u32 = 30;
const BIT_EXT: u32 = 31;

fn le16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn le32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Walks the presence bitmaps, yielding `(field index, offset)` of each field
/// of the radiotap namespace. Vendor namespaces are skipped whole. Parsing
/// ends at the last bitmap or at the first radiotap field this table does not
/// describe.
struct Walker<'a> {
    buf: &'a [u8],
    max: usize,
    arg: usize,
    shifter: u32,
    next_bitmap: usize,
    arg_index: usize,
    reset_on_ext: bool,
    radiotap_ns: bool,
    next_ns_data: usize,
}

impl Walker<'_> {
    fn next(&mut self) -> Result<Option<(usize, usize)>, RadiotapError> {
        loop {
            let bit = (self.arg_index % 32) as u32;
            if bit == BIT_EXT && self.shifter & 1 == 0 {
                return Ok(None);
            }
            if self.shifter & 1 != 0 {
                let (align, mut size) = match bit {
                    BIT_RADIOTAP_NS | BIT_EXT => (1, 0),
                    BIT_VENDOR_NS => (2, 6),
                    _ if self.radiotap_ns => match FIELDS.get(self.arg_index) {
                        Some(&(0, _)) | None => return Ok(None),
                        Some(&field) => field,
                    },
                    _ => (0, 0),
                };
                if align == 0 {
                    self.arg = self.next_ns_data;
                } else {
                    let pad = self.arg & (align - 1);
                    if pad != 0 {
                        self.arg += align - pad;
                    }
                    if bit == BIT_VENDOR_NS {
                        if self.arg + size > self.max {
                            return Err(RadiotapError::Malformed);
                        }
                        let vns_len = usize::from(le16(self.buf, self.arg + 4));
                        self.next_ns_data = self.arg + size + vns_len;
                        size += vns_len;
                    }
                    let this = self.arg;
                    self.arg += size;
                    if self.arg > self.max {
                        return Err(RadiotapError::Malformed);
                    }
                    match bit {
                        BIT_VENDOR_NS => {
                            self.reset_on_ext = true;
                            self.radiotap_ns = false;
                        }
                        BIT_RADIOTAP_NS => {
                            self.reset_on_ext = true;
                            self.radiotap_ns = true;
                        }
                        BIT_EXT => {
                            self.shifter = le32(self.buf, self.next_bitmap);
                            self.next_bitmap += 4;
                            self.arg_index = if self.reset_on_ext {
                                0
                            } else {
                                self.arg_index + 1
                            };
                            self.reset_on_ext = false;
                            continue;
                        }
                        _ => {
                            let index = self.arg_index;
                            self.shifter >>= 1;
                            self.arg_index += 1;
                            return Ok(Some((index, this)));
                        }
                    }
                }
            }
            self.shifter >>= 1;
            self.arg_index += 1;
        }
    }
}

/// Parses the receive fields of a radiotap header. Signal and noise land in
/// the slot of the antenna field that follows them; parsing stops once
/// [`RX_ANT_MAX`] antennas are seen.
pub fn parse(buf: &[u8]) -> Result<RxRadiotap, RadiotapError> {
    if buf.len() < 8 || buf[0] != 0 {
        return Err(RadiotapError::Malformed);
    }
    let max = usize::from(le16(buf, 2));
    if max < 8 || buf.len() < max {
        return Err(RadiotapError::Malformed);
    }
    let first = le32(buf, 4);
    let mut arg = 8;
    if first & (1 << BIT_EXT) != 0 {
        if arg + 4 > max {
            return Err(RadiotapError::Malformed);
        }
        while le32(buf, arg) & (1 << BIT_EXT) != 0 {
            arg += 4;
            if arg + 4 > max {
                return Err(RadiotapError::Malformed);
            }
        }
        arg += 4;
    }
    let mut walker = Walker {
        buf,
        max,
        arg,
        shifter: first,
        next_bitmap: 8,
        arg_index: 0,
        reset_on_ext: false,
        radiotap_ns: true,
        next_ns_data: 0,
    };
    let mut info = RxRadiotap {
        len: max,
        flags: 0,
        freq_mhz: 0,
        mcs_index: 0,
        bandwidth_mhz: 20,
        antenna: [0xff; RX_ANT_MAX],
        rssi_dbm: [i8::MIN; RX_ANT_MAX],
        noise_dbm: [i8::MAX; RX_ANT_MAX],
        self_injected: false,
    };
    let mut ant = 0;
    while ant < RX_ANT_MAX {
        let Some((index, off)) = walker.next()? else {
            break;
        };
        let f = &buf[off..];
        match index {
            1 => info.flags = f[0],
            3 => info.freq_mhz = le16(f, 0),
            5 => info.rssi_dbm[ant] = f[0] as i8,
            6 => info.noise_dbm[ant] = f[0] as i8,
            11 => {
                info.antenna[ant] = f[0];
                ant += 1;
            }
            15 => info.self_injected = true,
            19 => {
                if f[0] & 0x02 != 0 {
                    info.mcs_index = f[2] & 0x7f;
                }
                if f[0] & 0x01 != 0 && f[1] & 0x01 != 0 {
                    info.bandwidth_mhz = 40;
                }
            }
            21 => {
                if f[0] & 0x40 != 0 {
                    match f[3] & 0x1f {
                        1..=3 => info.bandwidth_mhz = 40,
                        4..=10 => info.bandwidth_mhz = 80,
                        _ => {}
                    }
                }
                info.mcs_index = (f[4] >> 4) & 0x0f;
            }
            _ => {}
        }
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(mcs: u8, width_mhz: u8, vht: bool) -> RateSel {
        RateSel {
            mcs,
            width_mhz,
            sgi: true,
            ldpc: true,
            stbc: true,
            vht,
        }
    }

    #[test]
    fn tx_headers_carry_rate_fields() {
        let ht = tx_header(&rate(3, 40, false)).unwrap();
        assert_eq!(ht.len(), 13);
        assert_eq!(
            &ht[10..],
            &[MCS_KNOWN, 0x01 | MCS_SGI | MCS_STBC_1 | MCS_LDPC, 3]
        );
        let vht = tx_header(&rate(8, 80, true)).unwrap();
        assert_eq!(vht.len(), 22);
        assert_eq!(&vht[12..15], &[VHT_FLAG_SGI | VHT_FLAG_STBC, 0x04, 0x81]);
        assert_eq!(vht[18], VHT_CODING_LDPC);
        assert_eq!(
            tx_header(&rate(1, 5, false)),
            Err(RadiotapError::UnsupportedWidth {
                vht: false,
                width_mhz: 5
            })
        );
        // The transmit header is self-describing: it parses as self-injected.
        let parsed = parse(&ht).unwrap();
        assert!(parsed.self_injected);
        assert_eq!((parsed.mcs_index, parsed.bandwidth_mhz), (3, 40));
    }

    #[test]
    fn per_chain_signal_from_extended_bitmaps() {
        // Word 0: FLAGS, CHANNEL, DBM_ANTSIGNAL, RADIOTAP_NS, EXT.
        // Words 1 and 2: DBM_ANTSIGNAL, ANTENNA, (RADIOTAP_NS + EXT on word 1).
        let w0: u32 = (1 << 1) | (1 << 3) | (1 << 5) | (1 << 29) | (1 << 31);
        let w1: u32 = (1 << 5) | (1 << 11) | (1 << 29) | (1 << 31);
        let w2: u32 = (1 << 5) | (1 << 11);
        let mut h = vec![0u8, 0, 0, 0];
        for w in [w0, w1, w2] {
            h.extend_from_slice(&w.to_le_bytes());
        }
        h.push(FLAG_FCS); // flags at 16
        h.push(0); // pad to 2 for channel
        h.extend_from_slice(&5745u16.to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes());
        h.push((-40i8) as u8); // overall signal
        h.extend_from_slice(&[(-42i8) as u8, 0]); // chain 0 signal, antenna 0
        h.extend_from_slice(&[(-45i8) as u8, 1]); // chain 1 signal, antenna 1
        let len = h.len() as u16;
        h[2..4].copy_from_slice(&len.to_le_bytes());
        let info = parse(&h).unwrap();
        assert_eq!(info.freq_mhz, 5745);
        assert_eq!(&info.antenna[..2], &[0, 1]);
        assert_eq!(&info.rssi_dbm[..3], &[-42, -45, i8::MIN]);
        let mut frame = h.clone();
        frame.extend_from_slice(&[0xaa, 0xbb, 1, 2, 3, 4]);
        assert_eq!(info.mpdu(&frame), Some(&[0xaa, 0xbb][..]));
    }

    #[test]
    fn rejects_truncated_headers() {
        assert_eq!(parse(&[0, 0, 8]), Err(RadiotapError::Malformed));
        assert_eq!(
            parse(&[0, 0, 12, 0, 0, 0, 0, 0]),
            Err(RadiotapError::Malformed)
        );
        // EXT set with no room for the next bitmap.
        assert_eq!(
            parse(&[0, 0, 8, 0, 0, 0, 0, 0x80]),
            Err(RadiotapError::Malformed)
        );
    }
}
