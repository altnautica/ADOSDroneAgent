//! Cumulative engine counters. They only grow; consumers take deltas over
//! their own interval.

/// Transmit-side counters of one [`crate::WfbTx`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxStats {
    /// Payloads handed to `push`.
    pub packets_in: u64,
    /// Bytes of those payloads, before any truncation.
    pub bytes_in: u64,
    /// Payloads longer than the maximum, cut to it.
    pub packets_truncated: u64,
    /// Data fragments emitted (payload-carrying and block-closing).
    pub data_fragments: u64,
    /// Parity fragments emitted.
    pub parity_fragments: u64,
    /// Session packets emitted.
    pub session_packets: u64,
    /// Bytes of every emitted frame, 802.11 header included.
    pub bytes_out: u64,
    /// Block-closing fragments sent because no payload arrived within the FEC
    /// timeout.
    pub fec_timeouts: u64,
    /// FEC blocks completed.
    pub blocks: u64,
    /// Session keys started (the first one included).
    pub sessions_started: u64,
    /// Current FEC parameters.
    pub fec_k: u8,
    pub fec_n: u8,
}

/// The session a receiver currently holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionInfo {
    pub epoch: u64,
    pub fec_k: u8,
    pub fec_n: u8,
}

/// Signal statistics of one receive chain of one adapter, over decoded data
/// fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AntennaStats {
    pub adapter: u32,
    pub chain: u8,
    pub frames: u64,
    pub rssi_sum_dbm: i64,
    pub snr_sum_db: i64,
    pub last_rssi_dbm: i8,
    pub last_snr_db: i8,
}

/// Receive-side counters of one [`crate::WfbRx`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RxStats {
    /// wfb packets examined (frames addressed to this plane, plus forwarded
    /// fragments).
    pub packets_all: u64,
    pub bytes_all: u64,
    /// Fragments or session packets that failed authentication or carried a
    /// session this plane refuses (wrong key, wrong channel id, an old epoch,
    /// a retired session key).
    pub decrypt_errors: u64,
    /// Session packets accepted, repeats of the current one included.
    pub session_packets: u64,
    /// Data fragments that decrypted: the "link is up" counter.
    pub packets_received: u64,
    /// Primary fragments rebuilt from parity.
    pub fec_recovered: u64,
    /// Payloads never delivered (beyond what FEC could rebuild).
    pub packets_lost: u64,
    /// Malformed or out-of-range packets.
    pub packets_bad: u64,
    /// Payloads delivered.
    pub packets_outgoing: u64,
    pub bytes_outgoing: u64,
    /// Unfinished blocks flushed because the reorder window was full.
    pub block_overrides: u64,
    /// Session in force, if any.
    pub session: Option<SessionInfo>,
    /// Per-adapter, per-chain signal over decoded data fragments.
    pub antennas: Vec<AntennaStats>,
}

impl RxStats {
    /// Accounts the signal of one decoded data fragment. Chains reporting
    /// `i8::MIN` carry no measurement and are skipped.
    pub(crate) fn log_signal(&mut self, adapter: u32, rssi_dbm: &[i8; 2], snr_db: &[i8; 2]) {
        for (chain, (&rssi, &snr)) in (0u8..).zip(rssi_dbm.iter().zip(snr_db)) {
            if rssi == i8::MIN {
                continue;
            }
            let entry = match self
                .antennas
                .iter_mut()
                .position(|a| a.adapter == adapter && a.chain == chain)
            {
                Some(i) => &mut self.antennas[i],
                None => {
                    self.antennas.push(AntennaStats {
                        adapter,
                        chain,
                        frames: 0,
                        rssi_sum_dbm: 0,
                        snr_sum_db: 0,
                        last_rssi_dbm: rssi,
                        last_snr_db: snr,
                    });
                    self.antennas.last_mut().expect("entry was just pushed")
                }
            };
            entry.frames += 1;
            entry.rssi_sum_dbm += i64::from(rssi);
            entry.snr_sum_db += i64::from(snr);
            entry.last_rssi_dbm = rssi;
            entry.last_snr_db = snr;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_is_kept_per_adapter_and_chain() {
        let mut s = RxStats::default();
        s.log_signal(1, &[-50, -60], &[20, 10]);
        s.log_signal(1, &[-52, i8::MIN], &[18, 0]);
        s.log_signal(2, &[-70, -71], &[5, 4]);
        assert_eq!(s.antennas.len(), 4);
        let a1c0 = s
            .antennas
            .iter()
            .find(|a| a.adapter == 1 && a.chain == 0)
            .unwrap();
        assert_eq!(
            (a1c0.frames, a1c0.rssi_sum_dbm, a1c0.last_rssi_dbm),
            (2, -102, -52)
        );
        let a1c1 = s
            .antennas
            .iter()
            .find(|a| a.adapter == 1 && a.chain == 1)
            .unwrap();
        assert_eq!(a1c1.frames, 1);
    }
}
