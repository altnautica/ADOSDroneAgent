//! Typed feed for in-process receivers: the same counters a `wfb_rx` stats
//! dump carries, handed over as values instead of stdout lines, so both paths
//! build the link block through one function.

use super::{LinkQualityMonitor, LinkStats, Pkt, RxAnt};

/// One stats interval's receive counters (what a `PKT` line carries).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RxInterval {
    pub all: i64,
    pub dec_err: i64,
    pub session: i64,
    pub data: i64,
    pub fec_recovered: i64,
    pub lost: i64,
    pub bad: i64,
    /// Payloads delivered.
    pub outgoing: i64,
    pub bytes_out: i64,
}

/// Signal over one interval's decoded frames (what an `RX_ANT` line carries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxSignal {
    pub rssi_min: i64,
    pub rssi_avg: i64,
    pub rssi_max: i64,
    pub snr_avg: i64,
    pub mcs_index: Option<u8>,
    pub bandwidth_mhz: Option<u8>,
}

impl LinkQualityMonitor {
    /// Feed one interval. `signal` is `None` when no frame decoded in it; the
    /// last signal then stands, as it does between `RX_ANT` lines.
    pub fn feed_interval(
        &mut self,
        iv: RxInterval,
        signal: Option<RxSignal>,
        now_iso: &str,
    ) -> LinkStats {
        if let Some(s) = signal {
            self.last_rx = Some(RxAnt {
                rssi_min: s.rssi_min,
                rssi_avg: s.rssi_avg,
                rssi_max: s.rssi_max,
                snr_avg: s.snr_avg,
                mcs_index: s.mcs_index,
                bandwidth_mhz: s.bandwidth_mhz,
            });
        }
        self.last_pkt = Some(Pkt {
            all: iv.all,
            dec_err: iv.dec_err,
            session: iv.session,
            data: iv.data,
            uniq: iv.data,
            fec_recovered: iv.fec_recovered,
            lost: iv.lost,
            bad: iv.bad,
            outgoing: iv.outgoing,
            b_outgoing: iv.bytes_out,
        });
        self.build(now_iso)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link_quality::LinkDiag;

    #[test]
    fn an_interval_builds_the_same_block_as_the_equivalent_stats_lines() {
        let mut lines = LinkQualityMonitor::new();
        lines.feed_line("1\tRX_ANT\t5805:3:20\t1\t40:-61:-55:-50:20:28:31", "t");
        let from_lines = lines
            .feed_line("1\tPKT\t50:9000:0:2:40:40:3:1:0:39:8000", "t")
            .unwrap();
        let mut typed = LinkQualityMonitor::new();
        let iv = RxInterval {
            all: 50,
            dec_err: 0,
            session: 2,
            data: 40,
            fec_recovered: 3,
            lost: 1,
            bad: 0,
            outgoing: 39,
            bytes_out: 8000,
        };
        let sig = RxSignal {
            rssi_min: -61,
            rssi_avg: -55,
            rssi_max: -50,
            snr_avg: 28,
            mcs_index: Some(3),
            bandwidth_mhz: Some(20),
        };
        let from_values = typed.feed_interval(iv, Some(sig), "t");
        assert_eq!(
            serde_json::to_value(&from_lines).unwrap(),
            serde_json::to_value(&from_values).unwrap()
        );
        assert_eq!(from_values.link_diag, LinkDiag::Healthy);
        // A quiet interval keeps the last signal and reports the silence.
        let quiet = typed.feed_interval(RxInterval::default(), None, "t");
        assert_eq!((quiet.rssi_dbm, quiet.link_diag), (-55.0, LinkDiag::Deaf));
    }
}
