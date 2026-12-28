//! The drone's own view of its Wi-Fi link: the `wifi` object of
//! `GET /api/telemetry`.
//!
//! A ground station cannot measure the link of a drone that is on a router, so
//! it takes the drone's word. It asks every second, so a task reads `iw`
//! every [`SAMPLE_PERIOD`] and the route answers from memory.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use ados_control_core::probe::{capture, offload, ProbeOutput};
use ados_control_core::readings::round1;
use ados_net::iw::{parse_stations, retry_pct};
use ados_protocol::netif::station_interface;
use serde::Serialize;
use tokio::time::MissedTickBehavior;

use super::setup::detect::host::Host;
use super::setup::status::net::wifi_rssi_dbm;

const SAMPLE_PERIOD: Duration = Duration::from_secs(2);
/// One `iw` read is given up on after this long.
const IW_TIMEOUT: Duration = Duration::from_millis(1500);
/// A sample older than this says nothing about the link now.
const MAX_AGE: Duration = Duration::from_secs(10);

/// The Wi-Fi link now. A figure the driver does not give is `null`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WifiLink {
    /// The access point the drone is joined to.
    pub bssid: Option<String>,
    pub signal_dbm: Option<i32>,
    /// The rate the drone last sent at.
    pub tx_mbps: Option<f64>,
    /// The share of the last transmissions that were retries, 0-100.
    pub retry_pct: Option<f64>,
}

/// The last sample and when it was taken; `None` without a link.
static LATEST: Mutex<Option<(Instant, WifiLink)>> = Mutex::new(None);

/// The link now, `None` without one or without a recent sample.
pub(crate) fn current() -> Option<WifiLink> {
    let latest = LATEST.lock().unwrap_or_else(PoisonError::into_inner);
    recent(latest.as_ref(), Instant::now())
}

fn recent(sample: Option<&(Instant, WifiLink)>, now: Instant) -> Option<WifiLink> {
    sample
        .filter(|(at, _)| now.duration_since(*at) <= MAX_AGE)
        .map(|(_, link)| link.clone())
}

/// Sample the link into [`LATEST`] forever.
pub async fn run_sampler() {
    let mut sampler = Sampler::default();
    let mut tick = tokio::time::interval(SAMPLE_PERIOD);
    // A figure needs a full period between two readings.
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let link = sampler.sample().await;
        let sample = link.map(|link| (Instant::now(), link));
        *LATEST.lock().unwrap_or_else(PoisonError::into_inner) = sample;
    }
}

/// The totals of one reading, and the link they count.
struct Totals {
    at: Instant,
    iface: String,
    bssid: String,
    tx: Option<(u64, u64)>,
}

#[derive(Default)]
struct Sampler {
    last: Option<Totals>,
}

impl Sampler {
    async fn sample(&mut self) -> Option<WifiLink> {
        let iface = offload(station_interface).await.flatten()?;
        let dump = capture("iw", &["dev", &iface, "station", "dump"], IW_TIMEOUT).await;
        let at = Instant::now();
        let name = iface.clone();
        let kernel_dbm = offload(move || wifi_rssi_dbm(&Host::default(), Some(&name)))
            .await
            .flatten()
            .map(|dbm| dbm as i32);
        self.observe(iface, &dump, kernel_dbm, at)
    }

    /// The link out of one reading of `iface`. `kernel_dbm`, the kernel's own
    /// signal figure, stands in where `iw` gives none.
    fn observe(
        &mut self,
        iface: String,
        dump: &ProbeOutput,
        kernel_dbm: Option<i32>,
        at: Instant,
    ) -> Option<WifiLink> {
        let before = self.last.take();
        let ProbeOutput::Ok(text) = dump else {
            // Without an answer from `iw` only the kernel says there is a link. It
            // is taken for the last one, so that one read that fails does not put
            // the drone on no access point.
            let last = before.filter(|b| b.iface == iface && at.duration_since(b.at) <= MAX_AGE);
            let bssid = last.as_ref().map(|b| b.bssid.clone());
            self.last = last;
            return kernel_dbm.map(|dbm| WifiLink {
                bssid,
                signal_dbm: Some(dbm),
                tx_mbps: None,
                retry_pct: None,
            });
        };
        let (bssid, station) = parse_stations(text).pop_first()?;
        let retries = before
            .filter(|b| b.iface == iface && b.bssid == bssid)
            .filter(|b| at.duration_since(b.at) <= MAX_AGE)
            .and_then(|b| b.tx)
            .zip(station.tx)
            .and_then(|(first, last)| retry_pct(first, last));
        self.last = Some(Totals {
            at,
            iface,
            bssid: bssid.clone(),
            tx: station.tx,
        });
        Some(WifiLink {
            bssid: Some(bssid),
            signal_dbm: station.signal_dbm.or(kernel_dbm),
            tx_mbps: station.tx_mbps,
            retry_pct: retries.map(round1),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::status::telemetry_body;
    use serde_json::json;

    const AP: &str = "02:00:00:00:01:01";

    /// A client's dump: `lines` under the access point `bssid`.
    fn dump(bssid: &str, lines: &str) -> ProbeOutput {
        ProbeOutput::Ok(format!("Station {bssid} (on wlan0)\n{lines}"))
    }

    fn counted(packets: u64, retries: u64) -> ProbeOutput {
        dump(
            AP,
            &format!(
                "\ttx packets:\t{packets}\n\ttx retries:\t{retries}\n\tsignal:  \t-61 [-63, -65] dBm\n\
                 \ttx bitrate:\t325.0 MBit/s VHT-MCS 7 80MHz short GI VHT-NSS 1\n"
            ),
        )
    }

    /// The last link of readings two seconds apart.
    fn after(dumps: &[ProbeOutput], kernel_dbm: Option<i32>) -> Option<WifiLink> {
        let t0 = Instant::now();
        let mut sampler = Sampler::default();
        let mut link = None;
        for (n, dump) in (0u32..).zip(dumps) {
            link = sampler.observe("wlan0".into(), dump, kernel_dbm, t0 + SAMPLE_PERIOD * n);
        }
        link
    }

    #[test]
    fn telemetry_carries_the_four_figures_of_the_link() {
        // The lifetime share would be 50%.
        let link = after(&[counted(1000, 1000), counted(1090, 1010)], None);
        let body = telemetry_body(None, None, link);
        assert_eq!(
            body,
            json!({"wifi": {"bssid": AP, "signal_dbm": -61, "tx_mbps": 325.0, "retry_pct": 10.0}})
        );
    }

    #[test]
    fn a_figure_the_driver_does_not_give_is_null() {
        let bare = || dump(AP, "\ttx packets:\t5000\n\ttx failed:\t2\n");
        let body = telemetry_body(None, None, after(&[bare(), bare()], Some(-70)));
        assert_eq!(
            body["wifi"],
            json!({"bssid": AP, "signal_dbm": -70, "tx_mbps": null, "retry_pct": null})
        );
    }

    #[test]
    fn totals_of_another_connection_give_no_retry_figure() {
        let share = |dumps: &[ProbeOutput]| after(dumps, None).unwrap().retry_pct;
        assert_eq!(share(&[counted(1000, 10)]), None, "one reading");
        assert_eq!(share(&[counted(5000, 10), counted(40, 20)]), None);
        let other = dump(
            "02:00:00:00:01:02",
            "\ttx packets:\t100\n\ttx retries:\t1\n",
        );
        assert_eq!(share(&[other, counted(1000, 10)]), None);
    }

    #[test]
    fn no_link_leaves_the_key_out() {
        let none = after(&[counted(1000, 10), ProbeOutput::Ok(String::new())], None);
        assert_eq!(telemetry_body(None, None, none), json!({}));
        assert_eq!(after(&[ProbeOutput::Unavailable], None), None);
        // A box where `iw` does not answer still has the kernel's figure.
        let link = after(&[ProbeOutput::Unavailable], Some(-55)).unwrap();
        assert_eq!((link.bssid, link.signal_dbm), (None, Some(-55)));
        // One read that fails leaves the drone on its access point.
        let link = after(&[counted(1000, 10), ProbeOutput::Unavailable], Some(-55)).unwrap();
        assert_eq!(link.bssid.as_deref(), Some(AP));
        assert_eq!(link.retry_pct, None);
    }

    #[test]
    fn an_old_sample_is_no_link() {
        let t0 = Instant::now();
        let sample = (t0, after(&[counted(1, 1)], None).unwrap());
        assert!(recent(Some(&sample), t0 + MAX_AGE).is_some());
        let late = t0 + MAX_AGE + Duration::from_secs(1);
        assert_eq!(recent(Some(&sample), late), None);
    }
}
