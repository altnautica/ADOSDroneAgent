//! What a drone's traffic costs on its radio group's channel.
//!
//! A group is one channel its drones share, so the station spends airtime, not
//! bitrate: the same video takes half as long to send at twice the rate. The
//! figures are measured ones: a drone's `main` video is 4.165 Mbps on the wire
//! for 4000 kbps out of the encoder, and its telemetry with every other small
//! frame it sends took 2.4 % of the channel at 13 Mbps, error correction
//! included.
//!
//! Frame preambles and the wait before each frame are not counted. They, the
//! station's own frames and retunes are what the share above
//! [`GROUP_BUDGET_PCT`] is left for.

/// The share of a group's channel its drones may use, percent.
pub const GROUP_BUDGET_PCT: f64 = 70.0;

/// Why a drone cannot send more on its group, in words for the operator.
pub const NO_CAPACITY: &str = "Not enough radio capacity";

/// What everything but video costs on the air, kbps with its error correction.
pub const TELEMETRY_AIR_KBPS: f64 = 312.0;

/// RTP packets and their headers over the encoder's bitrate.
const PACKET_OVERHEAD: f64 = 4.165 / 4.0;

/// The share of the channel one drone takes, percent: `video_kbps` from its
/// encoder with `fec` (`k` data in `n` sent packets), and `telemetry_kbps` on
/// the air as it is, both at `phy_mbps` (see [`crate::mcs::phy_mbps`]).
///
/// A rate or a block nothing can be sent with costs the whole channel and more,
/// so whatever asks finds no room.
pub fn drone_share_pct(video_kbps: u32, fec: (u8, u8), telemetry_kbps: f64, phy_mbps: f64) -> f64 {
    let (k, n) = fec;
    if k == 0 || phy_mbps <= 0.0 {
        return f64::INFINITY;
    }
    let sent_per_data = f64::from(n.max(k)) / f64::from(k);
    let video = f64::from(video_kbps) * PACKET_OVERHEAD * sent_per_data;
    (video + telemetry_kbps) / (phy_mbps * 1000.0) * 100.0
}

/// Whether a group whose drones take `shares` percent each is within its
/// budget.
pub fn fits(shares: impl IntoIterator<Item = f64>) -> bool {
    shares.into_iter().sum::<f64>() <= GROUP_BUDGET_PCT
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::VideoTier;
    use crate::hop::caps::LinkPhy;
    use crate::mcs::phy_mbps;

    const FEC: (u8, u8) = (8, 12);

    fn share(tier: VideoTier, mcs: u8) -> f64 {
        let rate = phy_mbps(mcs, &LinkPhy::BASELINE).unwrap();
        drone_share_pct(tier.settings().bitrate_kbps, FEC, TELEMETRY_AIR_KBPS, rate)
    }

    fn near(got: f64, want: f64) {
        assert!((got - want).abs() < 0.05, "{got:.2} is not {want}");
    }

    #[test]
    fn a_share_is_the_time_its_bits_take() {
        // 4000 * 4.165/4 * 1.5 = 6247.5 kbps of 13 000, and 312 of 13 000.
        near(share(VideoTier::Main, 1), 48.06 + 2.4);
        // 600 * 4.165/4 * 1.5 = 937.1 of 13 000.
        near(share(VideoTier::Low, 1), 7.21 + 2.4);
        // 50 * 4.165/4 * 1.5 = 78.1 of 13 000.
        near(share(VideoTier::Thumb, 1), 0.60 + 2.4);
        // Twice the rate, half the time.
        near(share(VideoTier::Main, 3), (48.06 + 2.4) / 2.0);
        // Telemetry alone, and twice the error correction.
        near(drone_share_pct(0, FEC, TELEMETRY_AIR_KBPS, 13.0), 2.4);
        near(drone_share_pct(4000, (4, 12), 0.0, 13.0), 2.0 * 48.06);
    }

    #[test]
    fn six_drones_on_a_group_leave_room_for_a_focus_only_at_the_higher_rate() {
        let group = |mcs, focused: usize| {
            let tier = move |n| [VideoTier::Low, VideoTier::Main][usize::from(n < focused)];
            (0..6).map(move |n| share(tier(n), mcs))
        };
        near(group(1, 0).sum(), 57.65);
        near(group(3, 0).sum(), 28.83);
        near(group(3, 1).sum(), 49.25);
        assert!(fits(group(1, 0)) && !fits(group(1, 1)));
        assert!(fits(group(3, 1)) && fits(group(3, 2)) && !fits(group(3, 3)));
    }

    #[test]
    fn a_link_with_no_rate_has_no_room() {
        assert!(!fits([drone_share_pct(50, FEC, 0.0, 0.0)]));
        assert!(!fits([drone_share_pct(50, (0, 0), 0.0, 13.0)]));
    }
}
