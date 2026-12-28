use super::*;

const STATIONS: &str = include_str!("testdata/station_dump.txt");
const SURVEY: &str = include_str!("testdata/survey_dump.txt");

/// A dump with one station's sent and retried totals.
fn station(packets: u64, retries: u64) -> String {
    format!(
        "Station 02:00:00:00:00:21 (on wlan1)\n\ttx packets:\t{packets}\n\ttx retries:\t{retries}\n"
    )
}

fn survey(active: u64, busy: u64) -> String {
    format!(
        "Survey data from wlan1\n\tfrequency:\t\t\t5180 MHz [in use]\n\
         \tchannel active time:\t\t{active} ms\n\tchannel busy time:\t\t{busy} ms\n"
    )
}

#[test]
fn a_station_dump_reads_by_mac() {
    let stations = parse_stations(STATIONS);
    assert_eq!(stations.len(), 2);
    assert_eq!(
        stations["02:00:00:00:00:21"],
        Station {
            signal_dbm: Some(-58),
            rx_mbps: Some(390.0),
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
fn a_survey_reads_the_channel_in_use_only() {
    assert_eq!(
        parse_survey(SURVEY),
        Some(Survey {
            active_ms: 1_284_310,
            busy_ms: 402_118,
        })
    );
    // A driver without airtime counters names the channel and nothing else.
    assert_eq!(
        parse_survey(
            "Survey data from wlan1\n\tfrequency:\t5180 MHz [in use]\n\tnoise:\t-95 dBm\n"
        ),
        None
    );
}

#[test]
fn airtime_and_retries_are_the_last_two_seconds_not_the_lifetime() {
    let t0 = Instant::now();
    let mut air = AirSampler::default();
    let mut read = |s: u64, sta: String, sur: String| {
        air.observe("wlan1", Some(&sta), Some(&sur), t0 + Duration::from_secs(s))
    };
    let figures = |r: RadioAir| {
        (
            r.busy_pct,
            r.stations.unwrap()["02:00:00:00:00:21"].retry_pct,
        )
    };
    // The lifetime figures would be 90% busy and 50% retried.
    let first = read(0, station(1000, 1000), survey(100_000, 90_000));
    assert_eq!(figures(first), (None, None));
    read(1, station(1045, 1005), survey(101_000, 90_300));
    let third = read(2, station(1090, 1010), survey(102_000, 90_600));
    assert_eq!(figures(third), (Some(30.0), Some(10.0)));
}

#[test]
fn a_station_that_rejoined_and_a_radio_that_restarted_have_no_figure() {
    let t0 = Instant::now();
    let mut air = AirSampler::default();
    let mut last = RadioAir::default();
    for (s, sent, active) in [(0, 5000, 90_000), (1, 5100, 91_000), (2, 40, 800)] {
        last = air.observe(
            "wlan1",
            Some(&station(sent, 0)),
            Some(&survey(active, active / 2)),
            t0 + Duration::from_secs(s),
        );
    }
    assert_eq!(last.busy_pct, None);
    assert_eq!(last.stations.unwrap()["02:00:00:00:00:21"].retry_pct, None);
}

#[test]
fn a_dump_that_cannot_be_read_is_unknown_not_empty() {
    let t0 = Instant::now();
    let mut air = AirSampler::default();
    for s in 0..3 {
        let at = t0 + Duration::from_secs(s);
        air.observe(
            "wlan1",
            Some(&station(100 * s, 0)),
            Some(&survey(1000 * s, 0)),
            at,
        );
    }
    let gone = air.observe("wlan1", None, None, t0 + Duration::from_secs(3));
    assert_eq!(gone, RadioAir::default());
    assert_eq!(gone.stations, None);
}

#[test]
fn a_handful_of_frames_is_no_retry_figure() {
    let t0 = Instant::now();
    let mut air = AirSampler::default();
    let mut last = RadioAir::default();
    for s in 0..3 {
        let at = t0 + Duration::from_secs(s);
        last = air.observe("wlan1", Some(&station(s, s)), None, at);
    }
    assert_eq!(last.stations.unwrap()["02:00:00:00:00:21"].retry_pct, None);
}
