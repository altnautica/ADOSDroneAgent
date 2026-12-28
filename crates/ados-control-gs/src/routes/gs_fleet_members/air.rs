//! What the hotspot radios say about their channel and their stations, from
//! `iw dev <if> survey dump` and `iw dev <if> station dump`.
//!
//! Both print totals since the radio came up or the station joined. Every
//! figure here is the change over the last two seconds; a total that went down
//! (a station that rejoined, a radio that restarted) has no figure until the
//! window is past it.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ados_control_core::probe::{capture, ProbeOutput};

use super::window::Window;

/// One `iw` read is given up on after this long, so a wedged driver never
/// holds the document back.
const IW_TIMEOUT: Duration = Duration::from_millis(900);

/// Fewer transmissions than this in the window say nothing about the share
/// that were retries.
const MIN_TRANSMISSIONS: u64 = 10;

/// One station as the last dump reads.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Station {
    pub signal_dbm: Option<i32>,
    /// The rate the station last sent at.
    pub rx_mbps: Option<f64>,
    /// Frames sent to the station and the retries that took, since it joined.
    pub tx: Option<(u64, u64)>,
}

/// The time a radio's channel was observed and the time it was busy, in
/// milliseconds since the radio came up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Survey {
    pub active_ms: u64,
    pub busy_ms: u64,
}

/// The first number of `text`, a unit or a per-antenna list after it.
fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
    text.split_whitespace().next()?.parse().ok()
}

/// The stations of an `iw … station dump`, by lowercase MAC.
pub fn parse_stations(text: &str) -> BTreeMap<String, Station> {
    let mut stations = BTreeMap::new();
    let mut current: Option<(String, Station, Option<u64>, Option<u64>)> = None;
    let mut finish = |done: Option<(String, Station, Option<u64>, Option<u64>)>| {
        if let Some((mac, mut station, packets, retries)) = done {
            station.tx = packets.zip(retries);
            stations.insert(mac, station);
        }
    };
    for line in text.lines().map(str::trim) {
        if let Some(mac) = line
            .strip_prefix("Station ")
            .and_then(|rest| rest.split_whitespace().next())
        {
            finish(current.take());
            current = Some((mac.to_ascii_lowercase(), Station::default(), None, None));
            continue;
        }
        let (Some((_, station, packets, retries)), Some((key, value))) =
            (current.as_mut(), line.split_once(':'))
        else {
            continue;
        };
        match key {
            "signal" => station.signal_dbm = number(value),
            "rx bitrate" => station.rx_mbps = number(value),
            "tx packets" => *packets = number(value),
            "tx retries" => *retries = number(value),
            _ => {}
        }
    }
    finish(current);
    stations
}

/// The channel the radio is on, out of an `iw … survey dump` that lists every
/// channel it knows. `None` when the driver keeps no airtime for it.
pub fn parse_survey(text: &str) -> Option<Survey> {
    let mut in_use = false;
    let (mut active_ms, mut busy_ms) = (None, None);
    for line in text.lines().map(str::trim) {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key {
            "frequency" => in_use = value.contains("[in use]"),
            "channel active time" if in_use => active_ms = number(value),
            "channel busy time" if in_use => busy_ms = number(value),
            _ => {}
        }
    }
    Some(Survey {
        active_ms: active_ms?,
        busy_ms: busy_ms?,
    })
}

/// The share of the window the channel was busy, 0-100.
fn busy_pct(window: &Window<Survey>) -> Option<f64> {
    let (first, last, _) = window.span()?;
    let active = last.active_ms.checked_sub(first.active_ms)?;
    let busy = last.busy_ms.checked_sub(first.busy_ms)?;
    (active > 0).then(|| (busy as f64 * 100.0 / active as f64).min(100.0))
}

/// The share of the window's transmissions to a station that were retries,
/// 0-100.
fn retry_pct(window: &Window<(u64, u64)>) -> Option<f64> {
    let (first, last, _) = window.span()?;
    let packets = last.0.checked_sub(first.0)?;
    let retries = last.1.checked_sub(first.1)?;
    let sent = packets + retries;
    (sent >= MIN_TRANSMISSIONS).then(|| retries as f64 * 100.0 / sent as f64)
}

/// One radio's figures now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RadioAir {
    pub busy_pct: Option<f64>,
    /// `None` when the station list could not be read.
    pub stations: Option<BTreeMap<String, StationAir>>,
}

/// One station's figures now.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StationAir {
    pub signal_dbm: Option<i32>,
    pub rx_mbps: Option<f64>,
    pub retry_pct: Option<f64>,
}

#[derive(Default)]
struct RadioTrack {
    survey: Window<Survey>,
    stations: HashMap<String, Window<(u64, u64)>>,
}

/// The totals of every hotspot radio over the last two seconds.
#[derive(Default)]
pub struct AirSampler {
    radios: HashMap<String, RadioTrack>,
}

impl AirSampler {
    /// Take one reading of `ifaces` and answer each one's figures.
    pub async fn sample(&mut self, ifaces: Vec<String>) -> HashMap<String, RadioAir> {
        let mut reads = tokio::task::JoinSet::new();
        for iface in ifaces {
            reads.spawn(async move {
                let station_dump = ["dev", &iface, "station", "dump"];
                let survey_dump = ["dev", &iface, "survey", "dump"];
                let (stations, survey) = tokio::join!(
                    capture("iw", &station_dump, IW_TIMEOUT),
                    capture("iw", &survey_dump, IW_TIMEOUT),
                );
                (iface, stations, survey)
            });
        }
        let mut read = Vec::new();
        while let Some(Ok(one)) = reads.join_next().await {
            read.push(one);
        }
        let now = Instant::now();
        self.radios
            .retain(|iface, _| read.iter().any(|(i, ..)| i == iface));
        read.into_iter()
            .map(|(iface, stations, survey)| {
                let text = |out: ProbeOutput| match out {
                    ProbeOutput::Ok(text) => Some(text),
                    ProbeOutput::Unavailable => None,
                };
                let air = self.observe(
                    &iface,
                    text(stations).as_deref(),
                    text(survey).as_deref(),
                    now,
                );
                (iface, air)
            })
            .collect()
    }

    /// One radio's figures from the text of its two dumps, `None` for a dump
    /// that could not be read.
    fn observe(
        &mut self,
        iface: &str,
        stations: Option<&str>,
        survey: Option<&str>,
        now: Instant,
    ) -> RadioAir {
        let track = self.radios.entry(iface.to_string()).or_default();
        match survey.and_then(parse_survey) {
            Some(reading) => track.survey.push(now, reading),
            None => track.survey.clear(),
        }
        let stations = stations.map(|text| {
            let seen = parse_stations(text);
            track.stations.retain(|mac, _| seen.contains_key(mac));
            seen.into_iter()
                .map(|(mac, station)| {
                    let window = track.stations.entry(mac.clone()).or_default();
                    match station.tx {
                        Some(tx) => window.push(now, tx),
                        None => window.clear(),
                    }
                    let air = StationAir {
                        signal_dbm: station.signal_dbm,
                        rx_mbps: station.rx_mbps,
                        retry_pct: retry_pct(window),
                    };
                    (mac, air)
                })
                .collect()
        });
        RadioAir {
            busy_pct: busy_pct(&track.survey),
            stations,
        }
    }
}

#[cfg(test)]
#[path = "air_tests.rs"]
mod tests;
