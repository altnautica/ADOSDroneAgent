//! The stations of a Wi-Fi interface, from `iw dev <if> station dump`.
//!
//! On an access point the dump lists its clients. On a client it lists one
//! station, the access point it is joined to, so that MAC is the BSSID.

use std::collections::BTreeMap;

/// Fewer transmissions than this say nothing about the share that were
/// retries.
const MIN_TRANSMISSIONS: u64 = 10;

/// One station as the last dump reads.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Station {
    pub signal_dbm: Option<i32>,
    /// The rate the station last sent at.
    pub rx_mbps: Option<f64>,
    /// The rate this node last sent to the station at.
    pub tx_mbps: Option<f64>,
    /// Frames sent to the station and the retries that took, since it joined.
    pub tx: Option<(u64, u64)>,
}

/// The first number of `text`, a unit or a per-antenna list after it.
pub fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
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
            "tx bitrate" => station.tx_mbps = number(value),
            "tx packets" => *packets = number(value),
            "tx retries" => *retries = number(value),
            _ => {}
        }
    }
    finish(current);
    stations
}

/// The share of the transmissions between two readings of [`Station::tx`] that
/// were retries, 0-100. `None` after a total that went down and for too few
/// transmissions.
pub fn retry_pct(first: (u64, u64), last: (u64, u64)) -> Option<f64> {
    let packets = last.0.checked_sub(first.0)?;
    let retries = last.1.checked_sub(first.1)?;
    let sent = packets + retries;
    (sent >= MIN_TRANSMISSIONS).then_some(retries as f64 * 100.0 / sent as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATIONS: &str = include_str!("testdata/station_dump.txt");

    #[test]
    fn a_station_dump_reads_by_mac() {
        let stations = parse_stations(STATIONS);
        assert_eq!(stations.len(), 2);
        assert_eq!(
            stations["02:00:00:00:00:21"],
            Station {
                signal_dbm: Some(-58),
                rx_mbps: Some(390.0),
                tx_mbps: Some(433.3),
                tx: Some((48_211, 1_903)),
            }
        );
        // A driver that has not heard the station yet leaves lines out.
        assert_eq!(
            stations["02:00:00:00:00:22"],
            Station {
                signal_dbm: Some(-71),
                ..Default::default()
            }
        );
        assert!(parse_stations("").is_empty());
    }

    #[test]
    fn retries_are_a_share_of_what_was_sent_in_between() {
        assert_eq!(retry_pct((1000, 1000), (1090, 1010)), Some(10.0));
        assert_eq!(retry_pct((1000, 0), (1008, 1)), None, "too few");
        assert_eq!(retry_pct((1000, 5), (40, 50)), None, "it joined again");
        assert_eq!(retry_pct((1000, 5), (2000, 0)), None);
    }
}
