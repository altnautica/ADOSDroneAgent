//! The data plane's 802.11n rates: what each MCS index carries, the SNR it
//! needs, and which rung a measured SNR supports.
//!
//! # Rung table
//!
//! Required-SNR figures are the standard 802.11n 20 MHz values; the trip
//! thresholds hold roughly 10 dB back from them, so a rung is only selected once
//! the link has real margin above the point it would start erroring:
//!
//! | rung  | PHY        | needs | trips at | held margin |
//! |-------|------------|-------|----------|-------------|
//! | MCS 1 | 13.0 Mbps  |  5 dB | floor    | —           |
//! | MCS 2 | 19.5 Mbps  |  9 dB | 15 dB    | 6 dB        |
//! | MCS 3 | 26.0 Mbps  | 11 dB | 21 dB    | 10 dB       |
//! | MCS 4 | 39.0 Mbps  | 15 dB | 24 dB    | 9 dB        |
//! | MCS 5 | 52.0 Mbps  | 18 dB | 30 dB    | 12 dB       |
//!
//! MCS 1 is the floor, not MCS 0: MCS 0 halves throughput for ~2 dB of extra
//! sensitivity, and the link is already at its FEC rescue rung by then.

use crate::hop::caps::LinkPhy;

/// The lowest rung the ladder will select.
pub const MCS_FLOOR: u8 = 1;

/// The highest rung the ladder will select regardless of configuration or SNR.
/// MCS 6/7 are 64-QAM 3/4 and 5/6: they need 21+ dB and buy little over MCS 5 on
/// a 20 MHz channel, and nothing in this tree has measured them on the RTL8812EU.
pub const LADDER_MAX_MCS: u8 = 5;

/// Default cap on the ladder's top rung.
///
/// Three, not five, on purpose. The rung table in this module is arithmetic from
/// standard 802.11n required-SNR figures, not a measurement of the `rtl8812eu`
/// driver: nothing here has verified that the driver applies MCS 4 or 5, or that
/// it holds them under load. Anything above 3 is bench-only until a sweep
/// measures this driver at three ranges and says otherwise.
pub const DEFAULT_LADDER_MAX_MCS: u8 = 3;

/// One rung of the SNR ladder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct McsRung {
    pub mcs_index: u8,
    /// Measured SNR at or above which this rung is selected.
    pub min_snr_db: f64,
    /// Standard 802.11n 20 MHz PHY rate, long GI.
    pub phy_mbps: f64,
    /// Standard 802.11n 20 MHz required SNR — the point this rung starts erroring.
    pub required_snr_db: f64,
}

/// 802.11n one-stream PHY rate of each MCS index at 20 MHz, long GI, in Mbps.
const HT20_MBPS: [f64; 8] = [6.5, 13.0, 19.5, 26.0, 39.0, 52.0, 58.5, 65.0];

/// The ladder, ascending. `min_snr_db` on the floor rung is negative infinity:
/// there is nothing below MCS 1 to fall to, so it accepts any measurement
/// including the pre-measurement 0.0 sentinel.
pub const MCS_LADDER: [McsRung; 5] = [
    McsRung {
        mcs_index: 1,
        min_snr_db: f64::NEG_INFINITY,
        phy_mbps: HT20_MBPS[1],
        required_snr_db: 5.0,
    },
    McsRung {
        mcs_index: 2,
        min_snr_db: 15.0,
        phy_mbps: HT20_MBPS[2],
        required_snr_db: 9.0,
    },
    McsRung {
        mcs_index: 3,
        min_snr_db: 21.0,
        phy_mbps: HT20_MBPS[3],
        required_snr_db: 11.0,
    },
    McsRung {
        mcs_index: 4,
        min_snr_db: 24.0,
        phy_mbps: HT20_MBPS[4],
        required_snr_db: 15.0,
    },
    McsRung {
        mcs_index: 5,
        min_snr_db: 30.0,
        phy_mbps: HT20_MBPS[5],
        required_snr_db: 18.0,
    },
];

/// Clamp a configured cap into the ladder's own bounds. A cap below the floor
/// pins the ladder to the floor (a legal way to disable climbing); a cap above
/// [`LADDER_MAX_MCS`] is clamped rather than rejected, because the config value
/// is operator-facing and a typo must not radiate an unmeasured rung.
pub fn clamp_cap(cap: u8) -> u8 {
    cap.clamp(MCS_FLOOR, LADDER_MAX_MCS)
}

/// The rung a measured SNR supports, ignoring any cap. `NaN` (never produced by
/// the stats parser, but cheap to be honest about) resolves to the floor.
pub fn rung_for_snr(snr_db: f64) -> u8 {
    if snr_db.is_nan() {
        return MCS_FLOOR;
    }
    // Highest rung first: the first threshold met wins.
    MCS_LADDER
        .iter()
        .rev()
        .find(|r| snr_db >= r.min_snr_db)
        .map(|r| r.mcs_index)
        .unwrap_or(MCS_FLOOR)
}

/// The rung a measured SNR supports under a configured cap — what the ladder
/// actually aims at.
pub fn target_mcs(snr_db: f64, cap: u8) -> u8 {
    rung_for_snr(snr_db).min(clamp_cap(cap))
}

/// Look up a rung's published figures, for logging a step with its rate.
pub fn rung(mcs_index: u8) -> Option<&'static McsRung> {
    MCS_LADDER.iter().find(|r| r.mcs_index == mcs_index)
}

/// SNR a rung needs over its 20 MHz figure at 40 MHz: twice the noise bandwidth.
pub const WIDE_SNR_PENALTY_DB: f64 = 3.0;
/// SNR LDPC saves over the convolutional code at these rates.
pub const LDPC_SNR_GAIN_DB: f64 = 2.0;

/// How far every rung's SNR threshold moves on `phy` relative to the 20 MHz
/// BCC table: +3 dB per doubling of width, -3 dB per halving, -2 dB with LDPC.
pub fn snr_offset_db(phy: &LinkPhy) -> f64 {
    let width = match phy.width_mhz {
        5 => -6.0,
        10 => -3.0,
        40 => WIDE_SNR_PENALTY_DB,
        _ => 0.0,
    };
    width - if phy.ldpc { LDPC_SNR_GAIN_DB } else { 0.0 }
}

/// An MCS index's PHY rate on `phy`: the 20 MHz figure scaled by data
/// subcarriers (108/52 at 40 MHz) or by the narrower clock (1/2 at 10, 1/4 at
/// 5 MHz). `None` above MCS 7.
pub fn phy_mbps(mcs_index: u8, phy: &LinkPhy) -> Option<f64> {
    let (num, den) = match phy.width_mhz {
        5 => (1.0, 4.0),
        10 => (1.0, 2.0),
        40 => (108.0, 52.0),
        _ => (1.0, 1.0),
    };
    HT20_MBPS
        .get(usize::from(mcs_index))
        .map(|mbps| mbps * num / den)
}

/// [`rung_for_snr`] with every threshold moved by [`snr_offset_db`].
pub fn rung_for_snr_on(snr_db: f64, phy: &LinkPhy) -> u8 {
    rung_for_snr(snr_db - snr_offset_db(phy))
}

/// [`target_mcs`] on `phy`.
pub fn target_mcs_on(snr_db: f64, cap: u8, phy: &LinkPhy) -> u8 {
    rung_for_snr_on(snr_db, phy).min(clamp_cap(cap))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snr_maps_to_the_documented_rung_at_every_boundary() {
        // (snr, expected rung) — on-threshold, just-below, and mid-band.
        let cases = [
            (f64::NEG_INFINITY, 1u8),
            (-10.0, 1),
            (0.0, 1),
            (14.9, 1),
            (15.0, 2),
            (15.1, 2),
            (20.9, 2),
            (21.0, 3),
            (21.1, 3),
            (23.9, 3),
            (24.0, 4),
            (24.1, 4),
            (29.9, 4),
            (30.0, 5),
            (30.1, 5),
            (35.0, 5),
            (f64::INFINITY, 5),
        ];
        for (snr, want) in cases {
            assert_eq!(
                rung_for_snr(snr),
                want,
                "snr {snr} must select MCS {want}, got {}",
                rung_for_snr(snr)
            );
        }
    }

    #[test]
    fn measured_bench_snr_selects_the_top_rung() {
        assert_eq!(rung_for_snr(35.0), LADDER_MAX_MCS);
    }

    #[test]
    fn missing_measurement_resolves_to_the_floor() {
        assert_eq!(rung_for_snr(0.0), MCS_FLOOR);
        assert_eq!(rung_for_snr(f64::NAN), MCS_FLOOR);
    }

    #[test]
    fn cap_is_clamped_into_the_ladder_bounds() {
        assert_eq!(clamp_cap(0), MCS_FLOOR);
        assert_eq!(clamp_cap(1), 1);
        assert_eq!(clamp_cap(3), 3);
        assert_eq!(clamp_cap(5), 5);
        // Above the hard ceiling, including the 0..=7 the wfb_tx arg accepts.
        assert_eq!(clamp_cap(6), LADDER_MAX_MCS);
        assert_eq!(clamp_cap(7), LADDER_MAX_MCS);
        assert_eq!(clamp_cap(255), LADDER_MAX_MCS);
    }

    #[test]
    fn target_never_exceeds_the_cap() {
        for cap in 0..=7u8 {
            let t = target_mcs(35.0, cap);
            assert!(
                t <= clamp_cap(cap) && t <= LADDER_MAX_MCS,
                "cap {cap} produced target {t}"
            );
        }
        assert_eq!(target_mcs(35.0, 3), 3);
        assert_eq!(target_mcs(35.0, 2), 2);
        // A cap above what SNR supports does not invent headroom.
        assert_eq!(target_mcs(16.0, 5), 2);
    }

    #[test]
    fn default_cap_is_three_and_is_a_legal_rung() {
        assert_eq!(DEFAULT_LADDER_MAX_MCS, 3);
        assert_eq!(clamp_cap(DEFAULT_LADDER_MAX_MCS), DEFAULT_LADDER_MAX_MCS);
        assert!(rung(DEFAULT_LADDER_MAX_MCS).is_some());
    }

    #[test]
    fn ladder_table_is_ordered_and_holds_margin() {
        for w in MCS_LADDER.windows(2) {
            assert!(w[1].mcs_index > w[0].mcs_index);
            assert!(w[1].min_snr_db > w[0].min_snr_db);
            assert!(w[1].phy_mbps > w[0].phy_mbps);
            assert!(w[1].required_snr_db > w[0].required_snr_db);
        }
        // Skip the floor: it has no threshold to hold margin against.
        for r in MCS_LADDER.iter().skip(1) {
            let margin = r.min_snr_db - r.required_snr_db;
            assert!(
                margin >= 6.0,
                "MCS {} holds only {margin} dB of margin",
                r.mcs_index
            );
        }
        assert_eq!(MCS_LADDER[0].mcs_index, MCS_FLOOR);
        assert_eq!(MCS_LADDER[MCS_LADDER.len() - 1].mcs_index, LADDER_MAX_MCS);
    }

    #[test]
    fn forty_megahertz_needs_three_more_db_and_ldpc_gives_two_back() {
        let wide = LinkPhy {
            width_mhz: 40,
            ldpc: false,
            stbc: false,
        };
        let wide_ldpc = LinkPhy { ldpc: true, ..wide };
        // 21 dB holds MCS 3 at 20 MHz but only MCS 2 at 40 MHz.
        assert_eq!(rung_for_snr_on(21.0, &LinkPhy::BASELINE), 3);
        assert_eq!(rung_for_snr_on(21.0, &wide), 2);
        assert_eq!(rung_for_snr_on(22.0, &wide_ldpc), 3);
        assert_eq!(phy_mbps(3, &wide), Some(54.0));
        assert_eq!(phy_mbps(5, &wide), Some(108.0));
        assert_eq!(
            phy_mbps(
                1,
                &LinkPhy {
                    width_mhz: 10,
                    ..wide
                }
            ),
            Some(6.5)
        );
    }
}
