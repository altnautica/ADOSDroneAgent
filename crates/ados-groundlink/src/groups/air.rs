//! How much of its channel a group's drones use.
//!
//! Every receiver prints, once a second, how many frames of its plane it heard
//! and how many bytes they held, error correction included, and the rate they
//! came at. That is what they cost in airtime; a receiver filters on its own
//! drone and plane, so the sum over a group's receivers counts each frame once.
//! What this station itself sends is not in it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use ados_link_model::hop::caps::LinkPhy;
use ados_link_model::mcs::phy_mbps;
use tokio::process::ChildStdout;

use ados_radio::session_epoch::PlaneEpochs;

/// Airtime of a frame besides its payload at 20 MHz: the preamble (36 us), the
/// wait before a frame (34 us) and the average random wait after it (67 us).
const FRAME_OVERHEAD_US: f64 = 137.0;
/// The rate assumed before a receiver named one: the slowest the drones send
/// their video at.
const UNKNOWN_MCS: u8 = 1;

/// The airtime heard since the service started, in microseconds.
#[derive(Debug, Clone, Default)]
pub struct AirMeter(Arc<AtomicU64>);

impl AirMeter {
    pub fn total_us(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn add(&self, us: f64) {
        self.0.fetch_add(us as u64, Ordering::Relaxed);
    }
}

/// Reads one receiver's stats stream into a meter.
#[derive(Debug)]
pub struct AirReader {
    meter: AirMeter,
    mcs: u8,
}

impl AirReader {
    pub fn new(meter: AirMeter) -> Self {
        Self {
            meter,
            mcs: UNKNOWN_MCS,
        }
    }

    /// Feed one line; anything but `RX_ANT` and `PKT` is ignored.
    pub fn feed_line(&mut self, line: &str) {
        let mut cols = line.trim_end().split('\t').skip(1);
        match (cols.next(), cols.next()) {
            (Some("RX_ANT"), Some(phy)) => {
                if let Some(mcs) = phy.split(':').nth(1).and_then(|m| m.parse().ok()) {
                    self.mcs = mcs;
                }
            }
            (Some("PKT"), Some(counts)) => {
                let mut counts = counts.split(':').map(|c| c.parse::<f64>().ok());
                if let (Some(Some(frames)), Some(Some(bytes))) = (counts.next(), counts.next()) {
                    self.meter.add(airtime_us(frames, bytes, self.mcs));
                }
            }
            _ => {}
        }
    }

    /// Read an aux or control receiver's stream to its end, saving the epochs
    /// it accepts.
    pub async fn follow(mut self, epochs: PlaneEpochs, stdout: ChildStdout) {
        let mut lines = ados_proc::lines::BoundedLines::new(stdout);
        while let Some(line) = lines.next_line().await {
            epochs.on_stats_line(&line).await;
            self.feed_line(&line);
        }
    }
}

fn airtime_us(frames: f64, bytes: f64, mcs: u8) -> f64 {
    let mbps = phy_mbps(mcs, &LinkPhy::BASELINE)
        .or_else(|| phy_mbps(UNKNOWN_MCS, &LinkPhy::BASELINE))
        .unwrap_or(1.0);
    frames * FRAME_OVERHEAD_US + bytes * 8.0 / mbps
}

/// Turns the running total into a share of the time that passed.
#[derive(Debug, Default)]
pub(super) struct AirShare {
    last: Option<(Instant, u64)>,
    pct: Option<f64>,
}

impl AirShare {
    /// The share of the last second or more, 0-100; `None` before the first.
    pub(super) fn sample(&mut self, meter: &AirMeter, now: Instant) -> Option<f64> {
        let total = meter.total_us();
        match self.last {
            None => self.last = Some((now, total)),
            Some((at, was)) => {
                let passed = now.saturating_duration_since(at).as_micros() as f64;
                if passed >= 1e6 {
                    let share = total.saturating_sub(was) as f64 * 100.0 / passed;
                    self.pct = Some((share.min(100.0) * 10.0).round() / 10.0);
                    self.last = Some((now, total));
                }
            }
        }
        self.pct
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_share_is_the_airtime_of_the_frames_heard() {
        let meter = AirMeter::default();
        let mut reader = AirReader::new(meter.clone());
        let mut share = AirShare::default();
        let t0 = Instant::now();
        assert_eq!(share.sample(&meter, t0), None);
        // 100 frames of 1300 bytes at MCS 3 (26 Mbps): 13.7 ms + 40 ms.
        reader.feed_line("1\tRX_ANT\t5745:3:20\t0\t100:-50:-48:-45:20:25:30");
        reader.feed_line("1\tPKT\t100:130000:0:1:90:80:0:0:0:80:100000");
        reader.feed_line("1\tSESSION\t70:1:8:12");
        assert_eq!(share.sample(&meter, t0 + Duration::from_secs(1)), Some(5.4));
        assert_eq!(share.sample(&meter, t0 + Duration::from_secs(2)), Some(0.0));
    }
}
