//! WFB link-quality monitor — parses the `wfb_rx -l 1000` stats stream.
//!
//! wfb-ng (v25+) emits, per stats
//! interval, one or more `RX_ANT` lines followed by one `PKT` line on the
//! receiver's stdout:
//!
//! ```text
//! <ts_ms>\tRX_ANT\t<freq>:<mcs>:<bw>\t<ant_hex>\t<cnt>:<rmin>:<ravg>:<rmax>:<smin>:<savg>:<smax>
//! <ts_ms>\tPKT\t<p_all>:<b_all>:<dec_err>:<sess>:<data>:<uniq>:<fec_rec>:<lost>:<bad>:<out>:<b_out>
//! ```
//!
//! We accumulate the latest RX_ANT and emit a unified [`LinkStats`] on every
//! line so RSSI/SNR freshness never depends on the matching PKT also parsing.
//! Fields drive the `wfb-stats.json` link-quality block and the reactive hop
//! trigger. Parsing is tab/colon split (no regex dependency).

use std::time::{Duration, Instant};

use serde::Serialize;

mod interval;
pub use interval::{RxInterval, RxSignal};

/// Current ISO-8601 UTC timestamp for the link-stats `timestamp` field.
pub fn now_iso() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// Default stats interval (the `-l 1000` ms → 1 s) used for the bitrate divisor.
const STATS_INTERVAL_S: f64 = 1.0;

/// How long a decoded uplink interval keeps standing for the link block once the
/// receivers stop decoding. The ground station's control-plane presence beacon
/// arrives every 10 s, so a hold just past that keeps a beacon-only link
/// continuously measured, while a link that has really gone quiet reverts to the
/// no-measurement block instead of reporting an old reading forever.
pub const UPLINK_HOLD_MAX: Duration = Duration::from_secs(12);

/// Two decoded intervals from different receivers count as the same stats
/// interval when they arrive within this window; the busier one then wins.
const SAME_INTERVAL: Duration = Duration::from_millis(1500);

/// The drone-side receiver a link measurement came from. Both decode the ground
/// station's one shared uplink transmitter: the control receiver hears its
/// presence beacons and hop acks, the aux receiver the continuous GCS stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UplinkPlane {
    Control,
    Aux,
}

/// A one-glance verdict on WHY the RX link is or is not carrying data, derived
/// from the `wfb_rx` PKT counters. `all` (packets captured off-air, pre-decrypt)
/// and `dec_err` (decrypt/session failures) separate the three failure modes that
/// otherwise all read as "no data": a deaf radio (`all==0`, no RF arriving), a
/// wrong-key / wrong-link_id link (`all>0` but `dec_err>0`, RF arriving but not
/// decodable), and a healthy link (`data>0`). On a drone, whose uplink is quiet
/// whenever no ground station transmits, a deaf interval reads as `no_peer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkDiag {
    /// No stats line observed yet (radio bringing up).
    Searching,
    /// `wfb_rx` alive but 0 packets captured off-air: no RF arriving (TX power /
    /// antenna / channel / the far end not transmitting).
    Deaf,
    /// Drone side only: the uplink receivers are alive but no frame from any
    /// ground station arrived; the ground station is off, out of range, or on
    /// another channel.
    NoPeer,
    /// RF arriving (`all>0`) but 0 decoded and decrypt errors present: keys don't
    /// match, or the link_id / channel_id differs between the two ends.
    MisKeyed,
    /// RF arriving but 0 decoded and corrupt frames present: interference / a
    /// too-weak-to-decode signal.
    Jammed,
    /// Decoded DATA packets are flowing: the link is up.
    Healthy,
}

/// A point-in-time link-quality snapshot (the `wfb-stats.json` link block).
#[derive(Debug, Clone, Serialize)]
pub struct LinkStats {
    pub rssi_dbm: f64,
    pub rssi_min: f64,
    pub rssi_max: f64,
    pub noise_dbm: f64,
    pub snr_db: f64,
    /// The MCS index frames actually ARRIVED at, from the receiving driver's
    /// radiotap header — i.e. the peer's real transmit rung, not a configured
    /// value. `None` until a frame decodes, never a confident 0: MCS 0 is a real
    /// (slowest) rung, so a 0 here would read as a measurement.
    ///
    /// This is the only honest source for "what modulation is this link running
    /// at" on a pure receiver: a ground station has no transmitter on the video
    /// radio port and cannot ask the drone's `wfb_tx` what it applied. It is also
    /// what catches a driver that accepts a `set_radio` and then ignores the rung
    /// (see the MCS ladder characterisation sweep in the WFB video runbook).
    pub mcs_index: Option<u8>,
    /// The channel width frames arrived at, in MHz. Pinned at 20 by every ADOS
    /// transmitter; surfaced so a peer running something else is visible rather
    /// than presenting as unexplained loss.
    pub bandwidth_mhz: Option<u8>,
    /// Decoded DATA packets this interval — the true "link is up" counter.
    pub packets_received: i64,
    /// All packets captured off-air this interval (pre-decrypt). `0` = deaf radio.
    pub packets_all: i64,
    /// Decrypt / session failures (wrong key or wrong link_id / channel_id).
    pub decrypt_errors: i64,
    /// Corrupt / undecodable frames (interference or a marginal signal).
    pub packets_bad: i64,
    /// Valid session-key packets seen (a peer with matching crypto is present).
    pub session_packets: i64,
    pub packets_lost: i64,
    pub fec_recovered: i64,
    pub fec_failed: i64,
    pub bitrate_kbps: i64,
    /// Payloads that never arrived, percent of those due this interval.
    pub loss_percent: f64,
    /// Payloads FEC had to rebuild, percent of those due this interval. It rises
    /// with loss on the air while `loss_percent` still reads zero.
    pub recovered_percent: f64,
    /// One-glance verdict derived from the counters above (deaf / no_peer /
    /// mis_keyed / jammed / healthy / searching).
    pub link_diag: LinkDiag,
    pub timestamp: String,
    /// The uplink receiver whose decoded interval this block reports. `None`
    /// for the no-measurement block and on a ground station.
    pub uplink_plane: Option<UplinkPlane>,
    /// When the decoded interval behind this block arrived. A block held across
    /// intervals that decoded nothing keeps its original instant, so its age is
    /// visible rather than passed off as current.
    #[serde(skip)]
    pub measured_at: Option<Instant>,
}

impl LinkStats {
    /// True when these numbers come from a real decode rather than the
    /// no-measurement defaults.
    ///
    /// The signal-strength fields are seeded with sentinels (`rssi_dbm -100`,
    /// `noise_dbm -95`, `snr_db 0`) and the rate fields with zeros, and a radio
    /// that has decoded nothing still carries exactly those. Published raw they
    /// are indistinguishable from a measurement: -100 dBm reads as a weak link
    /// and `loss_percent 0.0` reads as a perfect one, when the truth is that
    /// nothing was heard at all.
    ///
    /// One predicate for every consumer — the `wfb-stats.json` writer, the
    /// durable link-history emitters on both profiles — so a surface cannot
    /// start disagreeing with its own sidecar about whether a reading exists.
    /// Same real-decode gate [`crate::link_state::derive_link_state`] uses, so
    /// the state and the numbers always agree.
    pub fn is_measured(&self) -> bool {
        self.packets_received > 0
    }

    /// Valid decoded packets per second. `packets_received` is the count for
    /// ONE stats interval — `wfb_rx` zeroes its PKT counters after every dump
    /// (`vendor/wfb-ng/src/rx.cpp` `Aggregator::dump_stats`) — so the rate is
    /// that count over the interval, never a difference between two readings.
    pub fn valid_packets_per_s(&self) -> f64 {
        self.packets_received.max(0) as f64 / STATS_INTERVAL_S
    }

    /// Milliseconds since the decoded interval behind this block, or `None` when
    /// the block carries no timed measurement.
    pub fn age_ms(&self, now: Instant) -> Option<u64> {
        self.measured_at
            .map(|at| now.saturating_duration_since(at).as_millis() as u64)
    }
}

impl Default for LinkStats {
    fn default() -> Self {
        Self {
            rssi_dbm: -100.0,
            rssi_min: -100.0,
            rssi_max: -100.0,
            noise_dbm: -95.0,
            snr_db: 0.0,
            mcs_index: None,
            bandwidth_mhz: None,
            packets_received: 0,
            packets_all: 0,
            decrypt_errors: 0,
            packets_bad: 0,
            session_packets: 0,
            packets_lost: 0,
            fec_recovered: 0,
            fec_failed: 0,
            bitrate_kbps: 0,
            loss_percent: 0.0,
            recovered_percent: 0.0,
            link_diag: LinkDiag::Searching,
            timestamp: String::new(),
            uplink_plane: None,
            measured_at: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct RxAnt {
    rssi_min: i64,
    rssi_avg: i64,
    rssi_max: i64,
    snr_avg: i64,
    /// PHY rate frames arrived at, from the `<freq>:<mcs>:<bw>` group. `None`
    /// when the group is malformed — a missing rate must not discard an
    /// otherwise-good RSSI/SNR reading.
    mcs_index: Option<u8>,
    bandwidth_mhz: Option<u8>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Pkt {
    all: i64,
    dec_err: i64,
    session: i64,
    data: i64,
    uniq: i64,
    fec_recovered: i64,
    lost: i64,
    bad: i64,
    /// Payloads delivered.
    outgoing: i64,
    b_outgoing: i64,
}

/// Parse an `RX_ANT` line.
///
/// `<ts>\tRX_ANT\t<freq>:<mcs>:<bw>\t<antenna_id_hex>\t<cnt>:<rmin>:<ravg>:<rmax>:<smin>:<savg>:<smax>`
///
/// Emitted by `vendor/wfb-ng/src/rx.cpp:495-496`, whose format string is
/// `"%llu\tRX_ANT\t%u:%u:%u\t%llx\t%d:%d:%d:%d:%d:%d:%d"` over
/// `freq, mcs_index, bandwidth, antenna_id, count_all, rssi_{min,avg,max},
/// snr_{min,avg,max}`. The `<freq>:<mcs>:<bw>` group is the receiving driver's
/// own report of the PHY parameters the frames came in on, which makes `mcs`
/// there the peer's REAL transmit rung.
fn parse_rx_ant(line: &str) -> Option<RxAnt> {
    let cols: Vec<&str> = line.trim_end().split('\t').collect();
    if cols.len() < 5 || cols[1] != "RX_ANT" {
        return None;
    }
    let f: Vec<&str> = cols[4].split(':').collect();
    if f.len() < 7 {
        return None;
    }
    // The PHY group is best-effort: a malformed rate must never cost us the
    // signal-strength reading, which is what the link state machine runs on.
    let phy: Vec<&str> = cols[2].split(':').collect();
    let (mcs_index, bandwidth_mhz) = if phy.len() >= 3 {
        (phy[1].parse().ok(), phy[2].parse().ok())
    } else {
        (None, None)
    };
    Some(RxAnt {
        rssi_min: f[1].parse().ok()?,
        rssi_avg: f[2].parse().ok()?,
        rssi_max: f[3].parse().ok()?,
        snr_avg: f[5].parse().ok()?,
        mcs_index,
        bandwidth_mhz,
    })
}

/// Parse the colon-delimited tail of a `PKT` line:
/// `<p_all>:<b_all>:<dec_err>:<sess>:<data>:<uniq>:<fec_rec>:<lost>:<bad>:<out>:<b_out>`.
fn parse_pkt(line: &str) -> Option<Pkt> {
    let cols: Vec<&str> = line.trim_end().split('\t').collect();
    if cols.len() < 3 || cols[1] != "PKT" {
        return None;
    }
    let f: Vec<&str> = cols[2].split(':').collect();
    if f.len() < 11 {
        return None;
    }
    Some(Pkt {
        all: f[0].parse().ok()?,
        dec_err: f[2].parse().ok()?,
        session: f[3].parse().ok()?,
        data: f[4].parse().ok()?,
        uniq: f[5].parse().ok()?,
        fec_recovered: f[6].parse().ok()?,
        lost: f[7].parse().ok()?,
        bad: f[8].parse().ok()?,
        outgoing: f[9].parse().ok()?,
        b_outgoing: f[10].parse().ok()?,
    })
}

/// Derive the one-glance link verdict from the PKT counters. `seen` is false until
/// the first PKT line (radio still bringing up → searching). Order matters: a
/// healthy link (decoded data) wins regardless of stray errors; otherwise a deaf
/// radio (nothing off-air) is distinguished from a peer-present-but-undecodable
/// link by whether decrypt errors (wrong key/link_id) or bad frames (interference)
/// dominate.
fn link_diag_of(seen: bool, pkt: &Pkt) -> LinkDiag {
    if !seen {
        return LinkDiag::Searching;
    }
    if pkt.data > 0 {
        return LinkDiag::Healthy;
    }
    if pkt.all == 0 {
        return LinkDiag::Deaf;
    }
    if pkt.dec_err > 0 {
        return LinkDiag::MisKeyed;
    }
    if pkt.bad > 0 {
        return LinkDiag::Jammed;
    }
    // Hearing frames off-air but none classified yet: still acquiring.
    LinkDiag::Searching
}

/// Stateful aggregator: feed it `wfb_rx` stdout lines, read [`current`].
#[derive(Debug, Default)]
pub struct LinkQualityMonitor {
    last_rx: Option<RxAnt>,
    last_pkt: Option<Pkt>,
    latest: LinkStats,
}

impl LinkQualityMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one stdout line. Updates and returns the latest snapshot when the
    /// line is an RX_ANT or PKT; `None` for any other line.
    pub fn feed_line(&mut self, line: &str, now_iso: &str) -> Option<LinkStats> {
        if let Some(rx) = parse_rx_ant(line) {
            self.last_rx = Some(rx);
            return Some(self.build(now_iso));
        }
        if let Some(pkt) = parse_pkt(line) {
            self.last_pkt = Some(pkt);
            return Some(self.build(now_iso));
        }
        None
    }

    /// The most recent snapshot (defaults until the first stats line).
    pub fn current(&self) -> &LinkStats {
        &self.latest
    }

    fn build(&mut self, now_iso: &str) -> LinkStats {
        let (rssi_avg, rssi_min, rssi_max, snr, noise) = match self.last_rx {
            Some(rx) => {
                let snr = rx.snr_avg as f64;
                (
                    rx.rssi_avg as f64,
                    rx.rssi_min as f64,
                    rx.rssi_max as f64,
                    snr,
                    rx.rssi_avg as f64 - snr, // RTL adapters don't publish noise.
                )
            }
            None => (-100.0, -100.0, -100.0, 0.0, -95.0),
        };
        let pkt = self.last_pkt.unwrap_or_default();
        let _ = pkt.uniq; // parsed for completeness; not surfaced.
                          // bitrate = bytes-out-this-interval × 8 / interval (PKT counters reset each interval).
        let bitrate_kbps = (pkt.b_outgoing as f64 * 8.0 / STATS_INTERVAL_S / 1000.0) as i64;
        // Both ratios are over the payloads due. `data` is no denominator: it
        // counts every decoded fragment, parity and per-adapter copies included,
        // while `lost` counts payloads.
        let due = pkt.outgoing + pkt.lost;
        let percent_of_due = |n: i64| {
            if due > 0 {
                (n as f64 / due as f64 * 10_000.0).round() / 100.0
            } else {
                0.0
            }
        };
        let link_diag = link_diag_of(self.last_pkt.is_some(), &pkt);
        let stats = LinkStats {
            rssi_dbm: rssi_avg,
            rssi_min,
            rssi_max,
            noise_dbm: noise,
            snr_db: snr,
            // Measured PHY parameters: only ever what a decoded frame reported.
            // `last_rx` absent means nothing has arrived, so these stay None —
            // MCS 0 is a real rung and must never stand in for "unmeasured".
            mcs_index: self.last_rx.and_then(|rx| rx.mcs_index),
            bandwidth_mhz: self.last_rx.and_then(|rx| rx.bandwidth_mhz),
            packets_received: pkt.data,
            packets_all: pkt.all,
            decrypt_errors: pkt.dec_err,
            packets_bad: pkt.bad,
            session_packets: pkt.session,
            packets_lost: pkt.lost,
            fec_recovered: pkt.fec_recovered,
            fec_failed: pkt.lost, // upstream "lost" = beyond-FEC failures
            bitrate_kbps,
            loss_percent: percent_of_due(pkt.lost),
            recovered_percent: percent_of_due(pkt.fec_recovered),
            link_diag,
            timestamp: now_iso.to_string(),
            uplink_plane: None,
            measured_at: None,
        };
        self.latest = stats.clone();
        stats
    }
}

/// Folds every drone-side uplink receiver's stats into the one link block.
///
/// The block reports whichever receiver decoded packets most recently: the
/// control receiver alone decodes a packet only every few seconds (presence
/// beacons, hop acks) while the aux receiver decodes the continuous GCS stream,
/// so measuring from one plane alone left the block empty most of the time. A
/// decoded interval is then held, with its age, across intervals that decode
/// nothing, until [`UPLINK_HOLD_MAX`] passes.
#[derive(Debug, Default)]
pub struct UplinkAggregator {
    held: Option<LinkStats>,
}

impl UplinkAggregator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one receiver snapshot and return the block to publish.
    pub fn observe(&mut self, plane: UplinkPlane, stats: LinkStats, now: Instant) -> LinkStats {
        self.expire(now);
        if stats.is_measured() && self.supersedes_held(plane, &stats, now) {
            let block = LinkStats {
                uplink_plane: Some(plane),
                measured_at: Some(now),
                ..stats
            };
            self.held = Some(block.clone());
            return block;
        }
        match &self.held {
            Some(h) => h.clone(),
            // The drone cannot tell a deaf radio from a ground station that is
            // simply not transmitting, and the second is the common case.
            None => LinkStats {
                link_diag: if stats.link_diag == LinkDiag::Deaf {
                    LinkDiag::NoPeer
                } else {
                    stats.link_diag
                },
                ..stats
            },
        }
    }

    /// Whether a decoded interval from `plane` replaces the held measurement: it
    /// does when nothing is held, when it is the same receiver's newer interval,
    /// when the held one is from an earlier interval, or when it decoded at least
    /// as much in the same interval.
    fn supersedes_held(&self, plane: UplinkPlane, stats: &LinkStats, now: Instant) -> bool {
        match &self.held {
            None => true,
            Some(h) => {
                h.uplink_plane == Some(plane)
                    || h.age_ms(now)
                        .is_none_or(|age| age > SAME_INTERVAL.as_millis() as u64)
                    || stats.packets_received >= h.packets_received
            }
        }
    }

    /// A receiver's stats stream ended (process death). A measurement it took is
    /// no longer held; the returned block is what remains.
    pub fn plane_closed(&mut self, plane: UplinkPlane, now: Instant) -> LinkStats {
        self.expire(now);
        if self
            .held
            .as_ref()
            .is_some_and(|h| h.uplink_plane == Some(plane))
        {
            self.held = None;
        }
        self.held.clone().unwrap_or_default()
    }

    fn expire(&mut self, now: Instant) {
        if self.held.as_ref().is_some_and(|h| {
            h.measured_at
                .is_none_or(|at| now.saturating_duration_since(at) > UPLINK_HOLD_MAX)
        }) {
            self.held = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TS: &str = "2026-05-29T00:00:00+00:00";

    #[test]
    fn the_sentinel_snapshot_is_not_a_measurement() {
        // The boundary every link surface depends on. A radio that has decoded
        // nothing still carries rssi -100 / noise -95 / snr 0 / loss 0.0, and
        // published raw those read as a weak-but-lossless link that was never
        // observed. One decoded packet is the whole difference between "no
        // reading" and "a reading", so pin both sides of it.
        let none = LinkStats::default();
        assert!(
            !none.is_measured(),
            "the no-decode defaults must never count as a measurement"
        );
        assert_eq!(none.rssi_dbm, -100.0, "…and they really are sentinels");
        assert_eq!(none.loss_percent, 0.0);

        let one = LinkStats {
            packets_received: 1,
            ..LinkStats::default()
        };
        assert!(one.is_measured(), "one decoded packet is a measurement");
    }

    #[test]
    fn rx_ant_updates_rssi_snr_noise() {
        let mut m = LinkQualityMonitor::new();
        // ts  RX_ANT  freq:mcs:bw  ant  cnt:rmin:ravg:rmax:smin:savg:smax
        let line = "12345\tRX_ANT\t5745:1:20\t0\t100:-70:-60:-50:8:12:16";
        let s = m.feed_line(line, TS).expect("rx_ant parses");
        assert_eq!(s.rssi_dbm, -60.0);
        assert_eq!(s.rssi_min, -70.0);
        assert_eq!(s.rssi_max, -50.0);
        assert_eq!(s.snr_db, 12.0);
        assert_eq!(s.noise_dbm, -72.0); // rssi_avg - snr = -60 - 12
    }

    /// The `<freq>:<mcs>:<bw>` group is the receiving driver's report of the PHY
    /// rate frames arrived at — the peer's REAL transmit rung. This is the only
    /// honest `mcs_index` a pure receiver (a ground station) can produce, and it
    /// is what catches a driver that accepted a `set_radio` and ignored the rung.
    #[test]
    fn rx_ant_surfaces_the_measured_phy_rate() {
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("12345\tRX_ANT\t5745:3:20\t0\t100:-70:-60:-50:8:12:16", TS)
            .expect("rx_ant parses");
        assert_eq!(s.mcs_index, Some(3));
        assert_eq!(s.bandwidth_mhz, Some(20));
    }

    /// MCS 0 is a real (slowest) rung, so it must round-trip as `Some(0)` and
    /// never be confused with "no measurement".
    #[test]
    fn measured_mcs_zero_is_a_reading_not_an_absence() {
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("12345\tRX_ANT\t5745:0:20\t0\t100:-70:-60:-50:8:12:16", TS)
            .expect("rx_ant parses");
        assert_eq!(s.mcs_index, Some(0));
    }

    /// With nothing decoded the PHY fields stay absent — the same honesty gate
    /// the signal-strength fields use. A confident 0 here would render as "this
    /// link is running at MCS 0" on a link that has received nothing at all.
    #[test]
    fn phy_rate_is_absent_until_a_frame_decodes() {
        let m = LinkQualityMonitor::new();
        assert!(m.current().mcs_index.is_none());
        assert!(m.current().bandwidth_mhz.is_none());
        // A PKT line alone carries no PHY group, so it must not invent one.
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("12345\tPKT\t200:300000:0:1:180:170:5:20:0:160:250000", TS)
            .expect("pkt parses");
        assert!(s.mcs_index.is_none());
    }

    /// A malformed PHY group must not discard the RSSI/SNR reading the link state
    /// machine runs on — it degrades to no rate, not to no sample.
    #[test]
    fn malformed_phy_group_still_yields_signal_strength() {
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("12345\tRX_ANT\t5745\t0\t100:-70:-60:-50:8:12:16", TS)
            .expect("rx_ant still parses");
        assert_eq!(s.rssi_dbm, -60.0);
        assert_eq!(s.snr_db, 12.0);
        assert!(s.mcs_index.is_none());
        // A non-numeric rate likewise drops only the rate.
        let s = m
            .feed_line("12345\tRX_ANT\t5745:x:20\t0\t100:-70:-60:-50:8:12:16", TS)
            .expect("rx_ant still parses");
        assert_eq!(s.snr_db, 12.0);
        assert!(s.mcs_index.is_none());
        assert_eq!(s.bandwidth_mhz, Some(20));
    }

    #[test]
    fn pkt_updates_packets_loss_bitrate() {
        let mut m = LinkQualityMonitor::new();
        // PKT  p_all:b_all:dec_err:sess:data:uniq:fec_rec:lost:bad:out:b_out
        let line = "12345\tPKT\t200:300000:0:1:180:170:5:20:0:160:250000";
        let s = m.feed_line(line, TS).expect("pkt parses");
        assert_eq!(s.packets_received, 180);
        assert_eq!(s.packets_lost, 20);
        assert_eq!(s.fec_recovered, 5);
        assert_eq!(s.fec_failed, 20);
        // bitrate = 250000 * 8 / 1 / 1000 = 2000 kbps
        assert_eq!(s.bitrate_kbps, 2000);
        // loss = lost 20 / (delivered 160 + lost 20); the 180 decoded fragments
        // count parity too and would understate it.
        assert_eq!(s.loss_percent, 11.11);
        // recovered = 5 / (160 + 20)
        assert_eq!(s.recovered_percent, 2.78);
        // The formerly-discarded diagnostic counters are now surfaced.
        assert_eq!(s.packets_all, 200);
        assert_eq!(s.decrypt_errors, 0);
        assert_eq!(s.packets_bad, 0);
        assert_eq!(s.session_packets, 1);
        // Decoded data flowing → healthy.
        assert_eq!(s.link_diag, LinkDiag::Healthy);
    }

    #[test]
    fn link_diag_distinguishes_failure_modes() {
        // PKT layout: p_all:b_all:dec_err:sess:data:uniq:fec_rec:lost:bad:out:b_out
        // Deaf: nothing captured off-air (all==0) — no RF arriving.
        let mut m = LinkQualityMonitor::new();
        let s = m.feed_line("1\tPKT\t0:0:0:0:0:0:0:0:0:0:0", TS).unwrap();
        assert_eq!(s.link_diag, LinkDiag::Deaf);
        assert_eq!(s.packets_all, 0);

        // Mis-keyed: RF arriving (all>0) but 0 decoded + decrypt errors present.
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("1\tPKT\t120:80000:120:0:0:0:0:0:0:0:0", TS)
            .unwrap();
        assert_eq!(s.link_diag, LinkDiag::MisKeyed);
        assert_eq!(s.decrypt_errors, 120);

        // Jammed: RF arriving, 0 decoded, no decrypt errors, corrupt frames.
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("1\tPKT\t90:60000:0:0:0:0:0:0:90:0:0", TS)
            .unwrap();
        assert_eq!(s.link_diag, LinkDiag::Jammed);
        assert_eq!(s.packets_bad, 90);

        // Healthy: decoded data wins even with a few stray errors.
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("1\tPKT\t200:300000:2:1:180:180:0:0:1:160:250000", TS)
            .unwrap();
        assert_eq!(s.link_diag, LinkDiag::Healthy);
    }

    #[test]
    fn link_diag_searching_before_any_pkt_line() {
        // Default snapshot (no line yet) and an RX_ANT-only line are still searching.
        let m = LinkQualityMonitor::new();
        assert_eq!(m.current().link_diag, LinkDiag::Searching);
        let mut m = LinkQualityMonitor::new();
        let s = m
            .feed_line("1\tRX_ANT\t5745:1:20\t0\t10:-65:-55:-45:9:14:18", TS)
            .unwrap();
        assert_eq!(s.link_diag, LinkDiag::Searching);
    }

    #[test]
    fn rx_ant_then_pkt_combine() {
        let mut m = LinkQualityMonitor::new();
        m.feed_line("1\tRX_ANT\t5745:1:20\t0\t10:-65:-55:-45:9:14:18", TS);
        let s = m
            .feed_line("1\tPKT\t10:1000:0:1:90:90:0:10:0:80:100000", TS)
            .unwrap();
        // RX_ANT carried forward into the PKT emit.
        assert_eq!(s.rssi_dbm, -55.0);
        assert_eq!(s.snr_db, 14.0);
        assert_eq!(s.packets_received, 90);
        assert_eq!(s.bitrate_kbps, 800); // 100000*8/1000
    }

    #[test]
    fn trailing_extra_columns_tolerated() {
        let mut m = LinkQualityMonitor::new();
        // Some builds append extra counters after smax — must still parse.
        let line = "1\tRX_ANT\t5745:1:20\t0\t10:-65:-55:-45:9:14:18:99:99";
        assert!(m.feed_line(line, TS).is_some());
    }

    #[test]
    fn non_stats_line_returns_none() {
        let mut m = LinkQualityMonitor::new();
        assert!(m.feed_line("some random wfb_rx log line", TS).is_none());
        assert!(m.feed_line("", TS).is_none());
    }

    #[test]
    fn zero_denominator_is_zero_loss() {
        let mut m = LinkQualityMonitor::new();
        let s = m.feed_line("1\tPKT\t0:0:0:0:0:0:0:0:0:0:0", TS).unwrap();
        assert_eq!(s.loss_percent, 0.0);
        assert_eq!(s.packets_received, 0);
    }

    #[test]
    fn current_defaults_before_any_line() {
        let m = LinkQualityMonitor::new();
        assert_eq!(m.current().rssi_dbm, -100.0);
        assert_eq!(m.current().packets_received, 0);
    }

    fn interval(decoded: i64, rssi: f64) -> LinkStats {
        LinkStats {
            packets_received: decoded,
            packets_all: decoded,
            rssi_dbm: rssi,
            timestamp: TS.to_string(),
            ..LinkStats::default()
        }
    }

    #[test]
    fn the_aux_uplink_measures_the_link_while_the_control_plane_is_quiet() {
        let t0 = Instant::now();
        let mut agg = UplinkAggregator::new();
        // The control receiver's interval between presence beacons decodes nothing.
        let s = agg.observe(UplinkPlane::Control, interval(0, -100.0), t0);
        assert!(!s.is_measured());
        // The aux receiver decodes the continuous GCS stream in the same second.
        let s = agg.observe(
            UplinkPlane::Aux,
            interval(48, -52.0),
            t0 + Duration::from_millis(200),
        );
        assert!(s.is_measured());
        assert_eq!(s.uplink_plane, Some(UplinkPlane::Aux));
        assert_eq!(s.rssi_dbm, -52.0);
        // The next quiet control interval does not blank the block: the aux
        // measurement is held, and its age shows how old it is.
        let now = t0 + Duration::from_millis(1200);
        let s = agg.observe(UplinkPlane::Control, interval(0, -100.0), now);
        assert_eq!(s.packets_received, 48);
        assert_eq!(s.uplink_plane, Some(UplinkPlane::Aux));
        assert_eq!(s.age_ms(now), Some(1000));
    }

    #[test]
    fn a_held_measurement_expires_after_the_hold_window() {
        let t0 = Instant::now();
        let mut agg = UplinkAggregator::new();
        agg.observe(UplinkPlane::Control, interval(1, -60.0), t0);
        let inside = t0 + UPLINK_HOLD_MAX;
        assert!(agg
            .observe(UplinkPlane::Control, interval(0, -100.0), inside)
            .is_measured());
        let past = inside + Duration::from_millis(1);
        let s = agg.observe(UplinkPlane::Control, interval(0, -100.0), past);
        assert!(!s.is_measured());
        assert_eq!(s.uplink_plane, None);
        assert_eq!(s.age_ms(past), None);
    }

    #[test]
    fn the_busier_receiver_wins_within_one_interval() {
        let t0 = Instant::now();
        let mut agg = UplinkAggregator::new();
        agg.observe(UplinkPlane::Aux, interval(40, -50.0), t0);
        // A lone beacon on the control plane in the same second does not displace
        // the aux interval's richer measurement.
        let s = agg.observe(
            UplinkPlane::Control,
            interval(1, -58.0),
            t0 + Duration::from_millis(300),
        );
        assert_eq!(s.uplink_plane, Some(UplinkPlane::Aux));
        // A later interval from the control plane is newer and replaces it.
        let s = agg.observe(
            UplinkPlane::Control,
            interval(1, -58.0),
            t0 + Duration::from_millis(2000),
        );
        assert_eq!(s.uplink_plane, Some(UplinkPlane::Control));
    }

    #[test]
    fn a_closed_receiver_stops_standing_for_the_link() {
        let t0 = Instant::now();
        let mut agg = UplinkAggregator::new();
        agg.observe(UplinkPlane::Aux, interval(40, -50.0), t0);
        let s = agg.plane_closed(UplinkPlane::Aux, t0 + Duration::from_millis(100));
        assert!(!s.is_measured());
    }

    #[test]
    fn an_unmeasured_deaf_uplink_reads_as_no_peer() {
        let mut agg = UplinkAggregator::new();
        let deaf = LinkStats {
            link_diag: LinkDiag::Deaf,
            ..interval(0, -100.0)
        };
        let s = agg.observe(UplinkPlane::Control, deaf, Instant::now());
        assert_eq!(s.link_diag, LinkDiag::NoPeer);
    }
}
