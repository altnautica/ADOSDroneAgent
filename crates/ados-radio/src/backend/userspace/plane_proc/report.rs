//! The per-interval stats lines a plane prints on stdout, in the `wfb_rx` /
//! `wfb_tx` formats the agent's readers parse (`link_quality`, the ground
//! adapter tracker, `tx_liveness`), so a plane process stands in for the
//! wfb-ng binary without a reader change.

use std::collections::BTreeMap;

use ados_wfb_engine::RxStats;

/// Centre frequency of a 20 MHz channel number.
pub fn channel_mhz(ch: u8) -> u32 {
    match ch {
        14 => 2484,
        1..=13 => 2407 + 5 * u32::from(ch),
        _ => 5000 + 5 * u32::from(ch),
    }
}

/// Signal of one antenna over one interval's decoded frames.
#[derive(Debug, Clone, Copy)]
struct Ant {
    freq: u32,
    mcs: u8,
    bw: u8,
    count: u32,
    rssi: (i8, i64, i8),
    snr: (i8, i64, i8),
}

/// One receive plane's interval state.
#[derive(Debug, Default)]
pub struct RxReport {
    prev: RxStats,
    /// Keyed `(adapter index, chain)`: the antenna id is `index << 8 | chain`.
    ants: BTreeMap<(u32, u8), Ant>,
}

impl RxReport {
    /// Account one decoded data frame's per-chain signal; chains reporting
    /// `i8::MIN` carry no measurement.
    pub fn note_decoded(
        &mut self,
        index: u32,
        freq: u32,
        mcs: u8,
        bw: u8,
        rssi: &[i8],
        snr: &[i8],
    ) {
        for (chain, (&r, &s)) in (0u8..).zip(rssi.iter().zip(snr)) {
            if r == i8::MIN {
                continue;
            }
            let a = self.ants.entry((index, chain)).or_insert(Ant {
                freq,
                mcs,
                bw,
                count: 0,
                rssi: (r, 0, r),
                snr: (s, 0, s),
            });
            (a.freq, a.mcs, a.bw) = (freq, mcs, bw);
            a.count += 1;
            a.rssi = (a.rssi.0.min(r), a.rssi.1 + i64::from(r), a.rssi.2.max(r));
            a.snr = (a.snr.0.min(s), a.snr.1 + i64::from(s), a.snr.2.max(s));
        }
    }

    /// Close the interval at the receiver's counters: the `RX_ANT` lines, then
    /// the `PKT` line that ends the dump.
    pub fn lines(&mut self, ts_ms: u64, now: &RxStats) -> Vec<String> {
        let mut out: Vec<String> = std::mem::take(&mut self.ants)
            .into_iter()
            .map(|((index, chain), a)| {
                let n = i64::from(a.count);
                format!(
                    "{ts_ms}\tRX_ANT\t{}:{}:{}\t{:x}\t{}:{}:{}:{}:{}:{}:{}",
                    a.freq,
                    a.mcs,
                    a.bw,
                    (u64::from(index) << 8) | u64::from(chain),
                    a.count,
                    a.rssi.0,
                    a.rssi.1 / n,
                    a.rssi.2,
                    a.snr.0,
                    a.snr.1 / n,
                    a.snr.2,
                )
            })
            .collect();
        let p = &self.prev;
        let d = |a: u64, b: u64| a.saturating_sub(b);
        let data = d(now.packets_received, p.packets_received);
        out.push(format!(
            "{ts_ms}\tPKT\t{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            d(now.packets_all, p.packets_all),
            d(now.bytes_all, p.bytes_all),
            d(now.decrypt_errors, p.decrypt_errors),
            d(now.session_packets, p.session_packets),
            data,
            data,
            d(now.fec_recovered, p.fec_recovered),
            d(now.packets_lost, p.packets_lost),
            d(now.packets_bad, p.packets_bad),
            d(now.packets_outgoing, p.packets_outgoing),
            d(now.bytes_outgoing, p.bytes_outgoing),
        ));
        self.prev = now.clone();
        out
    }
}

/// Cumulative transmit counts of one plane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TxCounts {
    pub fec_timeouts: u64,
    pub packets_in: u64,
    pub bytes_in: u64,
    pub packets_injected: u64,
    pub bytes_injected: u64,
    pub packets_dropped: u64,
    pub packets_truncated: u64,
}

/// One transmit plane's interval state.
#[derive(Debug, Default)]
pub struct TxReport {
    prev: TxCounts,
}

impl TxReport {
    /// The interval's `PKT` line:
    /// `fec_timeouts:p_in:b_in:p_injected:b_injected:p_dropped:p_truncated`.
    pub fn line(&mut self, ts_ms: u64, now: TxCounts) -> String {
        let p = self.prev;
        let d = |a: u64, b: u64| a.saturating_sub(b);
        self.prev = now;
        format!(
            "{ts_ms}\tPKT\t{}:{}:{}:{}:{}:{}:{}",
            d(now.fec_timeouts, p.fec_timeouts),
            d(now.packets_in, p.packets_in),
            d(now.bytes_in, p.bytes_in),
            d(now.packets_injected, p.packets_injected),
            d(now.bytes_injected, p.bytes_injected),
            d(now.packets_dropped, p.packets_dropped),
            d(now.packets_truncated, p.packets_truncated),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link_quality::LinkQualityMonitor;

    #[test]
    fn receive_lines_parse_back_through_the_link_monitor() {
        let mut r = RxReport::default();
        r.note_decoded(0, channel_mhz(149), 2, 20, &[-50, -60], &[30, 20]);
        r.note_decoded(0, channel_mhz(149), 2, 20, &[-54, i8::MIN], &[26, 0]);
        let now = RxStats {
            packets_all: 12,
            packets_received: 10,
            packets_lost: 1,
            bytes_outgoing: 9000,
            ..RxStats::default()
        };
        let lines = r.lines(5, &now);
        assert_eq!(lines[0], "5\tRX_ANT\t5745:2:20\t0\t2:-54:-52:-50:26:28:30");
        assert_eq!(lines[1], "5\tRX_ANT\t5745:2:20\t1\t1:-60:-60:-60:20:20:20");
        let mut mon = LinkQualityMonitor::new();
        let block = lines
            .iter()
            .filter_map(|l| mon.feed_line(l, "t"))
            .last()
            .unwrap();
        assert_eq!(
            (
                block.packets_received,
                block.packets_all,
                block.packets_lost
            ),
            (10, 12, 1)
        );
        assert_eq!(block.mcs_index, Some(2));
        // The next interval counts only what came after.
        let lines = r.lines(6, &now);
        assert_eq!(lines, vec!["6\tPKT\t0:0:0:0:0:0:0:0:0:0:0".to_string()]);
    }

    #[test]
    fn transmit_line_parses_as_the_liveness_signal() {
        let mut t = TxReport::default();
        let now = TxCounts {
            packets_in: 3,
            bytes_in: 300,
            packets_injected: 6,
            bytes_injected: 900,
            packets_dropped: 1,
            ..TxCounts::default()
        };
        let pkt = crate::tx_liveness::parse_tx_pkt(&t.line(1, now)).unwrap();
        assert_eq!(
            (pkt.bytes_in, pkt.bytes_injected, pkt.packets_dropped),
            (300, 900, 1)
        );
        let pkt = crate::tx_liveness::parse_tx_pkt(&t.line(2, now)).unwrap();
        assert_eq!((pkt.bytes_in, pkt.bytes_injected), (0, 0));
    }

    #[test]
    fn channel_numbers_map_to_centre_frequencies() {
        assert_eq!(
            (
                channel_mhz(1),
                channel_mhz(14),
                channel_mhz(36),
                channel_mhz(165)
            ),
            (2412, 2484, 5180, 5825)
        );
    }
}
