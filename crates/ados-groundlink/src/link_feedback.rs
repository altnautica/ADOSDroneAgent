//! Report what this receiver actually decoded back to each transmitting drone.
//!
//! The drone's adaptive bitrate ladder needs a measured loss figure, and a
//! transmitting node structurally cannot produce one for its own downlink: a
//! single radio in monitor mode does not capture its own injected frames. This
//! ground station does decode the stream and does count the losses, so it sends
//! that count up the aux uplink once a second and the drone's ladder steps on a
//! real sample.
//!
//! Best-effort by design. The feedback is an optimisation of the video rate, not
//! a control path: a datagram that does not arrive costs one sample, and the
//! drone's own staleness gate parks the ladder if enough of them go missing. So
//! a send error is counted and dropped, never retried into a backlog that would
//! deliver a stale measurement late — a late loss figure is worse than none,
//! because the ladder would act on a link state that has already moved.

use std::time::{Duration, Instant};

use ados_link_model::link_quality::LinkStats;
use ados_protocol::aux_mux::{self, AuxChannel};
use ados_protocol::link_feedback::LinkFeedback;
use tokio::net::UdpSocket;

use crate::wfb_rx::SlotLinks;

/// How often a sample is reported. Matches the drone ladder's own 1 Hz tick, so
/// each tick there has at most one fresh sample to consider and the two sides
/// cannot beat against each other.
pub const FEEDBACK_INTERVAL: Duration = Duration::from_secs(1);

/// Build the wire record from a receive-side snapshot.
///
/// `has_measurement` is the same real-decode gate the link-state derivation
/// uses: an empty timestamp with zero decoded packets is the default sentinel
/// meaning "nothing decoded", NOT "a clean link". Reporting the sentinel as a
/// measurement would tell the drone its link is perfect at the exact moment the
/// ground station went deaf, which is the most damaging possible lie here — it
/// would hold or raise the rate on a link that had just failed.
pub fn feedback_from(stats: &LinkStats, target_slot: u8) -> LinkFeedback {
    let has_measurement = !stats.timestamp.is_empty() && stats.packets_received > 0;
    LinkFeedback {
        loss_percent: if has_measurement {
            stats.loss_percent
        } else {
            0.0
        },
        rssi_dbm: stats.rssi_dbm,
        snr_db: stats.snr_db,
        packets_received: stats.packets_received.clamp(0, i64::from(u32::MAX)) as u32,
        fec_failed: stats.fec_failed.clamp(0, i64::from(u32::MAX)) as u32,
        bitrate_kbps: stats.bitrate_kbps.clamp(0, i64::from(u32::MAX)) as u32,
        has_measurement,
        recovered_percent: has_measurement.then_some(stats.recovered_percent),
        target_slot,
    }
}

/// One aux frame per slot whose video receiver is reporting at `now`, each
/// addressed to the drone it measures. The uplink reaches every drone on the
/// channel in one transmission, so a frame without its slot would hand each of
/// them the loss of one.
fn feedback_frames(links: &SlotLinks, now: Instant) -> Vec<Vec<u8>> {
    links
        .measured(now)
        .iter()
        .filter_map(|(slot, stats)| {
            aux_mux::encode(
                AuxChannel::LinkFeedback,
                &feedback_from(stats, *slot).encode(),
            )
        })
        .collect()
}

/// 1 Hz feedback emitter. Runs until the task is aborted with its generation.
///
/// `aux_tx_port` is the aux uplink ingress of the radio group `links` belong to:
/// every drone measured here is on that group. It is the same port the
/// relay-proxy request lane and the GCS uplink already write to, so this adds a
/// channel to a lane that is already spawned rather than a second transmitter.
pub async fn run(links: SlotLinks, aux_tx_port: u16) {
    let sock = match UdpSocket::bind("127.0.0.1:0").await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "link_feedback_socket_bind_failed");
            return;
        }
    };
    let target = format!("127.0.0.1:{aux_tx_port}");
    let mut tick = tokio::time::interval(FEEDBACK_INTERVAL);
    let mut send_errors: u64 = 0;
    loop {
        tick.tick().await;
        for frame in feedback_frames(&links, Instant::now()) {
            if let Err(e) = sock.send_to(&frame, &target).await {
                send_errors = send_errors.saturating_add(1);
                // Log the first failure and then every 60th, so a persistently
                // down uplink leaves a trail without flooding a 1 Hz loop into
                // the log.
                if send_errors == 1 || send_errors.is_multiple_of(60) {
                    tracing::warn!(error = %e, target = %target, send_errors, "link_feedback_send_failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured() -> LinkStats {
        LinkStats {
            packets_received: 485,
            loss_percent: 24.29,
            recovered_percent: 3.5,
            rssi_dbm: -36.0,
            snr_db: 12.4,
            fec_failed: 25,
            bitrate_kbps: 2242,
            timestamp: "2026-07-31T12:00:00Z".to_string(),
            ..LinkStats::default()
        }
    }

    #[test]
    fn a_real_snapshot_reports_its_loss() {
        let fb = feedback_from(&measured(), 1);
        assert!(fb.has_measurement);
        assert!((fb.loss_percent - 24.29).abs() < 0.001);
        assert_eq!(fb.recovered_percent, Some(3.5));
        assert_eq!(fb.packets_received, 485);
        assert_eq!(fb.fec_failed, 25);
        assert_eq!(fb.bitrate_kbps, 2242);
    }

    #[test]
    fn the_default_sentinel_is_not_reported_as_a_clean_link() {
        // The regression this guards: LinkStats::default() has loss_percent 0.0
        // and packets_received 0. Shipping that as a measurement would tell the
        // drone "0% loss" at the moment this receiver went deaf.
        let fb = feedback_from(&LinkStats::default(), 1);
        assert!(
            !fb.has_measurement,
            "the no-decode sentinel must not claim to be a measurement"
        );
    }

    #[test]
    fn a_timestamped_snapshot_with_no_packets_is_still_not_a_measurement() {
        let stats = LinkStats {
            timestamp: "2026-07-31T12:00:00Z".to_string(),
            packets_received: 0,
            ..LinkStats::default()
        };
        assert!(!feedback_from(&stats, 1).has_measurement);
    }

    #[test]
    fn loss_is_zeroed_when_there_is_no_measurement_so_it_cannot_be_read_raw() {
        // A consumer that ignores the flag must not find a stale loss figure
        // sitting in the field.
        let stats = LinkStats {
            loss_percent: 99.0,
            packets_received: 0,
            ..LinkStats::default()
        };
        let fb = feedback_from(&stats, 1);
        assert!(!fb.has_measurement);
        assert_eq!(fb.loss_percent, 0.0);
    }

    #[test]
    fn counters_beyond_u32_saturate_rather_than_wrapping() {
        let stats = LinkStats {
            packets_received: i64::MAX,
            fec_failed: i64::MAX,
            bitrate_kbps: i64::MAX,
            timestamp: "t".to_string(),
            ..LinkStats::default()
        };
        let fb = feedback_from(&stats, 1);
        assert_eq!(fb.packets_received, u32::MAX);
        assert_eq!(fb.fec_failed, u32::MAX);
        assert_eq!(fb.bitrate_kbps, u32::MAX);
    }

    #[test]
    fn every_measured_drone_gets_its_own_link_and_a_silent_one_gets_nothing() {
        let now = Instant::now();
        let links = SlotLinks::default();
        links.record(1, measured(), now);
        links.record(
            2,
            LinkStats {
                loss_percent: 1.0,
                ..measured()
            },
            now,
        );
        let decode = |at: Instant| -> Vec<(u8, f64)> {
            feedback_frames(&links, at)
                .iter()
                .map(|frame| {
                    let (channel, inner) = aux_mux::decode(frame).expect("decode");
                    assert_eq!(channel, AuxChannel::LinkFeedback);
                    let fb = LinkFeedback::decode(inner).expect("record");
                    (fb.target_slot, fb.loss_percent)
                })
                .collect()
        };
        assert_eq!(decode(now), vec![(1, 24.29), (2, 1.0)]);
        // A receiver that stopped reporting has no measurement to repeat.
        let later = now + crate::wfb_rx::links::LINK_FRESH;
        links.record(2, measured(), later);
        assert_eq!(decode(later), vec![(2, 24.29)]);
    }
}
