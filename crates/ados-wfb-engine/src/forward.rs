//! Relay datagrams: a 17-byte radio header followed by one wfb packet (the
//! frame minus its 802.11 header), sent by a relay receiver to an aggregating
//! receiver.
//!
//! Header layout: `adapter:u8 | antenna:[u8; 4] | rssi_dbm:[i8; 4] |
//! noise_dbm:[i8; 4] | freq_mhz:u16 (big-endian) | mcs:u8 | bandwidth_mhz:u8`.
//! Unused antenna slots are `0xff`, with rssi `i8::MIN` and noise `i8::MAX`;
//! noise is `rssi - snr`.

use crate::rx::RxMeta;

pub const FORWARD_HEADER_LEN: usize = 17;
const ANT_SLOTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardHeader {
    pub adapter: u8,
    pub antenna: [u8; ANT_SLOTS],
    pub rssi_dbm: [i8; ANT_SLOTS],
    pub noise_dbm: [i8; ANT_SLOTS],
    pub freq_mhz: u16,
    pub mcs_index: u8,
    pub bandwidth_mhz: u8,
}

impl ForwardHeader {
    /// Header for a frame received with `meta`; chains reporting `i8::MIN` are
    /// left unused.
    pub fn from_meta(meta: &RxMeta, freq_mhz: u16, mcs_index: u8, bandwidth_mhz: u8) -> Self {
        let mut hdr = Self {
            // The datagram carries one byte of adapter identity.
            adapter: meta.adapter as u8,
            antenna: [0xff; ANT_SLOTS],
            rssi_dbm: [i8::MIN; ANT_SLOTS],
            noise_dbm: [i8::MAX; ANT_SLOTS],
            freq_mhz,
            mcs_index,
            bandwidth_mhz,
        };
        let mut slot = 0;
        for (chain, (&rssi, &snr)) in (0u8..).zip(meta.rssi_dbm.iter().zip(&meta.snr_db)) {
            if rssi == i8::MIN {
                continue;
            }
            hdr.antenna[slot] = chain;
            hdr.rssi_dbm[slot] = rssi;
            hdr.noise_dbm[slot] = rssi.saturating_sub(snr);
            slot += 1;
        }
        hdr
    }

    /// Receive metadata for the engine: the first two used antenna slots, SNR
    /// as `rssi - noise` (0 when noise is unknown). The datagram carries no
    /// timestamp, so `tsf_us` is 0.
    pub fn to_meta(&self) -> RxMeta {
        let mut meta = RxMeta {
            rssi_dbm: [i8::MIN; 2],
            snr_db: [0; 2],
            adapter: u32::from(self.adapter),
            tsf_us: 0,
        };
        let used = (0..ANT_SLOTS).filter(|&i| self.antenna[i] != 0xff).take(2);
        for (dst, src) in used.enumerate() {
            let rssi = self.rssi_dbm[src];
            meta.rssi_dbm[dst] = rssi;
            if self.noise_dbm[src] != i8::MAX {
                meta.snr_db[dst] = rssi.saturating_sub(self.noise_dbm[src]);
            }
        }
        meta
    }

    /// Appends the 17-byte header.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.adapter);
        out.extend_from_slice(&self.antenna);
        out.extend(self.rssi_dbm.iter().map(|&v| v as u8));
        out.extend(self.noise_dbm.iter().map(|&v| v as u8));
        out.extend_from_slice(&self.freq_mhz.to_be_bytes());
        out.push(self.mcs_index);
        out.push(self.bandwidth_mhz);
    }

    /// Splits a relay datagram into header and wfb packet.
    pub fn parse(datagram: &[u8]) -> Option<(Self, &[u8])> {
        if datagram.len() < FORWARD_HEADER_LEN {
            return None;
        }
        let (h, packet) = datagram.split_at(FORWARD_HEADER_LEN);
        let signed = |range: std::ops::Range<usize>| {
            let mut v = [0i8; ANT_SLOTS];
            for (dst, &src) in v.iter_mut().zip(&h[range]) {
                *dst = src as i8;
            }
            v
        };
        let hdr = Self {
            adapter: h[0],
            antenna: [h[1], h[2], h[3], h[4]],
            rssi_dbm: signed(5..9),
            noise_dbm: signed(9..13),
            freq_mhz: u16::from_be_bytes([h[13], h[14]]),
            mcs_index: h[15],
            bandwidth_mhz: h[16],
        };
        Some((hdr, packet))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trips_with_meta() {
        let meta = RxMeta {
            rssi_dbm: [-48, -53],
            snr_db: [30, 25],
            adapter: 1,
            tsf_us: 99,
        };
        let hdr = ForwardHeader::from_meta(&meta, 5745, 1, 20);
        let mut datagram = Vec::new();
        hdr.encode(&mut datagram);
        assert_eq!(datagram.len(), FORWARD_HEADER_LEN);
        assert_eq!(&datagram[13..15], &5745u16.to_be_bytes());
        datagram.extend_from_slice(&[0x01, 0xaa]);
        let (parsed, packet) = ForwardHeader::parse(&datagram).unwrap();
        assert_eq!(parsed, hdr);
        assert_eq!(packet, &[0x01, 0xaa]);
        let back = parsed.to_meta();
        assert_eq!(
            (back.rssi_dbm, back.snr_db, back.adapter),
            ([-48, -53], [30, 25], 1)
        );
    }

    #[test]
    fn missing_chain_leaves_slot_unused() {
        let meta = RxMeta {
            rssi_dbm: [i8::MIN, -60],
            snr_db: [0, 12],
            adapter: 0,
            tsf_us: 0,
        };
        let hdr = ForwardHeader::from_meta(&meta, 0, 0, 20);
        assert_eq!(hdr.antenna, [1, 0xff, 0xff, 0xff]);
        assert_eq!(hdr.to_meta().rssi_dbm, [-60, i8::MIN]);
        assert!(ForwardHeader::parse(&[0; 16]).is_none());
    }
}
