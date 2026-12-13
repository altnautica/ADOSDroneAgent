//! Per-second link blocks for the userspace receive planes: the engine's
//! cumulative counters become one interval, fed through the same builder the
//! `wfb_rx` stats lines go through.

use ados_radio_wire::RateKind;
use ados_wfb_engine::{AntennaStats, RxStats};

use crate::link_quality::{LinkQualityMonitor, LinkStats, RxInterval, RxSignal};

/// One receive plane's interval state.
#[derive(Debug, Default)]
pub(super) struct RxLink {
    prev: RxStats,
    mon: LinkQualityMonitor,
    /// MCS and width of the last decoded frame.
    phy: (Option<u8>, Option<u8>),
    seq: u64,
    latest: Option<LinkStats>,
}

impl RxLink {
    /// Record the PHY a decoded frame came in on.
    pub(super) fn note_phy(&mut self, kind: RateKind, rate: u8, width_mhz: u8) {
        let mcs = matches!(kind, RateKind::Ht | RateKind::Vht).then_some(rate);
        self.phy = (mcs, Some(width_mhz));
    }

    /// Close one interval at the receiver's current counters.
    pub(super) fn fold(&mut self, now: RxStats, now_iso: &str) {
        let d = |a: u64, b: u64| a.saturating_sub(b) as i64;
        let p = &self.prev;
        let iv = RxInterval {
            all: d(now.packets_all, p.packets_all),
            dec_err: d(now.decrypt_errors, p.decrypt_errors),
            session: d(now.session_packets, p.session_packets),
            data: d(now.packets_received, p.packets_received),
            fec_recovered: d(now.fec_recovered, p.fec_recovered),
            lost: d(now.packets_lost, p.packets_lost),
            bad: d(now.packets_bad, p.packets_bad),
            bytes_out: d(now.bytes_outgoing, p.bytes_outgoing),
        };
        let signal = interval_signal(&p.antennas, &now.antennas, self.phy);
        self.latest = Some(self.mon.feed_interval(iv, signal, now_iso));
        self.seq += 1;
        self.prev = now;
    }

    /// The latest block and its sequence number (advances once per fold).
    pub(super) fn latest(&self) -> Option<(u64, LinkStats)> {
        self.latest.clone().map(|l| (self.seq, l))
    }
}

/// Signal over the interval's decoded frames: each chain's mean over the
/// interval; the average and SNR come from the strongest chain (what
/// diversity reception delivers), min and max span the chains.
fn interval_signal(
    prev: &[AntennaStats],
    now: &[AntennaStats],
    phy: (Option<u8>, Option<u8>),
) -> Option<RxSignal> {
    let means: Vec<(i64, i64)> = now
        .iter()
        .filter_map(|a| {
            let before = prev
                .iter()
                .find(|b| b.adapter == a.adapter && b.chain == a.chain);
            let (f0, r0, s0) =
                before.map_or((0, 0, 0), |b| (b.frames, b.rssi_sum_dbm, b.snr_sum_db));
            let frames = a.frames.saturating_sub(f0) as i64;
            (frames > 0).then(|| ((a.rssi_sum_dbm - r0) / frames, (a.snr_sum_db - s0) / frames))
        })
        .collect();
    let best = means.iter().max_by_key(|m| m.0)?;
    Some(RxSignal {
        rssi_min: means.iter().map(|m| m.0).min()?,
        rssi_avg: best.0,
        rssi_max: best.0,
        snr_avg: best.1,
        mcs_index: phy.0,
        bandwidth_mhz: phy.1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ant(chain: u8, frames: u64, rssi_sum: i64, snr_sum: i64) -> AntennaStats {
        AntennaStats {
            adapter: 1,
            chain,
            frames,
            rssi_sum_dbm: rssi_sum,
            snr_sum_db: snr_sum,
            last_rssi_dbm: 0,
            last_snr_db: 0,
        }
    }

    #[test]
    fn signal_is_the_interval_mean_of_the_strongest_chain() {
        let prev = [ant(0, 10, -600, 200), ant(1, 10, -700, 150)];
        // This interval: chain 0 got 10 frames at -50, chain 1 10 at -65.
        let now = [ant(0, 20, -1100, 450), ant(1, 20, -1350, 300)];
        let s = interval_signal(&prev, &now, (Some(2), Some(20))).unwrap();
        assert_eq!(
            (s.rssi_avg, s.rssi_min, s.rssi_max, s.snr_avg),
            (-50, -65, -50, 25)
        );
        assert_eq!(s.mcs_index, Some(2));
        // No new frames on any chain: no signal for the interval.
        assert_eq!(interval_signal(&now, &now, (None, None)), None);
    }

    #[test]
    fn folds_count_only_the_interval() {
        let mut l = RxLink::default();
        let mut s = RxStats {
            packets_all: 100,
            packets_received: 90,
            ..RxStats::default()
        };
        l.fold(s.clone(), "t");
        s.packets_all = 130;
        s.packets_received = 110;
        l.fold(s, "t");
        let (seq, block) = l.latest().unwrap();
        assert_eq!(
            (seq, block.packets_all, block.packets_received),
            (2, 30, 20)
        );
    }
}
