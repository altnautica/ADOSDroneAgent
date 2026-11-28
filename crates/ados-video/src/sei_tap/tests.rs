//! The tap's SEI reader against streams the real injector builds, and the
//! latency it reports on wall time and on the simulator's clock.

use std::time::Instant;

use ados_protocol::simclock::wire::Tick;

use super::parse::{
    nal_units, parse_sei_latency_ns, parse_we_frame_id, remove_emulation_prevention, WeFrameId,
    WE_FRAME_SEI_UUID,
};
use super::*;
use crate::sei::{build_sei_nal, emulation_prevent, ADOS_LATENCY_SEI_UUID};

const MS: u64 = 1_000_000;
/// A realistic wall-clock timestamp; the low-byte matrix varies only its last
/// byte.
const REALISTIC_NS_BASE: u64 = 0x18C6_7F5B_0638_E200;
const THREE_BYTE: &[u8] = &[0, 0, 1];
const FOUR_BYTE: &[u8] = &[0, 0, 0, 1];
const SLICE: &[u8] = &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x10];

/// A SEI NAL followed by a VCL slice introduced by `start_code`.
fn stream(ns: u64, start_code: &[u8]) -> Vec<u8> {
    let mut s = build_sei_nal(ns);
    s.extend_from_slice(start_code);
    s.extend_from_slice(&[0x65, 0x88]);
    s
}

/// A user-data-unregistered SEI NAL carrying `payload`, escaped as the
/// injector escapes.
fn sei(payload: &[u8]) -> Vec<u8> {
    let mut rbsp = vec![0x05, payload.len() as u8];
    rbsp.extend_from_slice(payload);
    rbsp.push(0x80);
    let mut out = vec![0, 0, 0, 1, 0x06];
    emulation_prevent(&rbsp, &mut out);
    out
}

/// The simulator camera's identity SEI.
fn we_sei(seq: u64, sim_time_ns: u64, cam: u32) -> Vec<u8> {
    let mut p = WE_FRAME_SEI_UUID.to_vec();
    p.extend_from_slice(&seq.to_le_bytes());
    p.extend_from_slice(&sim_time_ns.to_le_bytes());
    p.extend_from_slice(&cam.to_le_bytes());
    p.extend_from_slice(&0u32.to_le_bytes());
    sei(&p)
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

#[test]
fn three_byte_start_code_round_trips_every_low_byte() {
    // A NAL ends where the NEXT START CODE BEGINS. Deriving it from the next
    // payload start assumed the 4-byte form and lost a real trailing 0x00 to
    // the padding trim behind a 3-byte start code.
    for low in [0x00u64, 0x01, 0x02, 0x03, 0x7F, 0x80, 0xFF] {
        let ns = REALISTIC_NS_BASE | low;
        assert_eq!(
            parse_sei_latency_ns(&stream(ns, THREE_BYTE)),
            Some(ns),
            "3-byte, {low:#04x}"
        );
        assert_eq!(
            parse_sei_latency_ns(&stream(ns, FOUR_BYTE)),
            Some(ns),
            "4-byte, {low:#04x}"
        );
    }
}

#[test]
fn trailing_zero_padding_is_trimmed_off_the_nal_extent() {
    let ns = REALISTIC_NS_BASE | 0xAB;
    let padded = cat(&[&build_sei_nal(ns), &[0, 0], THREE_BYTE, &[0x65, 0x88]]);
    assert_eq!(parse_sei_latency_ns(&padded), Some(ns));
    // The trim controls where the NAL ends, so that is what is asserted.
    let sei: Vec<_> = nal_units(&padded)
        .into_iter()
        .filter(|(t, _)| *t == 6)
        .collect();
    assert_eq!(sei.len(), 1);
    assert_eq!(
        *sei[0].1.last().unwrap(),
        0x80,
        "the SEI must end on its stop bit"
    );
}

#[test]
fn no_marker_empty_input_and_a_foreign_uuid_read_as_none() {
    assert_eq!(
        parse_sei_latency_ns(&cat(&[FOUR_BYTE, &[0x65, 0x88, 0x99]])),
        None
    );
    assert_eq!(parse_sei_latency_ns(b""), None);
    let mut foreign = [0u8; 16].to_vec();
    foreign.extend_from_slice(&12345u64.to_be_bytes());
    assert_eq!(parse_sei_latency_ns(&sei(&foreign)), None);
}

#[test]
fn finds_the_marker_after_a_non_matching_nal() {
    let ns = REALISTIC_NS_BASE | 0x5C;
    let s = cat(&[FOUR_BYTE, &[0x67, 0x42, 0x00], &build_sei_nal(ns)]);
    assert_eq!(parse_sei_latency_ns(&s), Some(ns));
}

/// Timestamps whose bytes contain a `00 00 0x` run, so escaping fires.
const ESCAPING_NS: [u64; 6] = [
    0x1234_0000_0100_0000,
    0x18C6_0000_0200_00AB,
    0x0000_0000_0000_0003,
    0x18C6_7F00_0003_0080,
    0x18C6_7F5B_0000_0100,
    0x0000_0100_0000_0001,
];

#[test]
fn emulation_prevention_round_trips() {
    for ns in ESCAPING_NS {
        let mut raw = vec![0x05, 24];
        raw.extend_from_slice(&ADOS_LATENCY_SEI_UUID);
        raw.extend_from_slice(&ns.to_be_bytes());
        raw.push(0x80);
        let mut escaped = Vec::new();
        emulation_prevent(&raw, &mut escaped);
        assert!(
            escaped.len() > raw.len(),
            "{ns:#018x} inserted no escape bytes"
        );
        assert_eq!(remove_emulation_prevention(&escaped), raw, "{ns:#018x}");
        assert_eq!(parse_sei_latency_ns(&stream(ns, FOUR_BYTE)), Some(ns));
    }
}

#[test]
fn length_prefixed_nal_units_parse_too() {
    let ns = REALISTIC_NS_BASE | 0x11;
    // The injector's NAL without its start code, length-prefixed.
    let nal = &build_sei_nal(ns)[4..];
    let s = cat(&[&(nal.len() as u32).to_be_bytes(), nal]);
    assert_eq!(parse_sei_latency_ns(&s), Some(ns));
}

#[test]
fn the_frame_identity_parses_and_the_newest_wins() {
    let s = cat(&[
        &we_sei(7, 1_000 * MS, 1),
        SLICE,
        &we_sei(8, 1_100 * MS, 1),
        SLICE,
    ]);
    assert_eq!(
        parse_we_frame_id(&s),
        Some(WeFrameId {
            seq: 8,
            sim_time_ns: 1_100 * MS,
            cam: 1
        })
    );
    // The latency marker is a different message: neither reads the other.
    assert_eq!(parse_sei_latency_ns(&s), None);
    assert_eq!(parse_we_frame_id(&cat(&[&build_sei_nal(123), SLICE])), None);
    // An identity whose bytes need escaping (zero runs) round-trips.
    assert_eq!(
        parse_we_frame_id(&cat(&[&we_sei(0, 0, 0), SLICE])),
        Some(WeFrameId {
            seq: 0,
            sim_time_ns: 0,
            cam: 0
        })
    );
}

fn tick(seq: u32, sim_ms: u64) -> Tick {
    Tick {
        flags: 0,
        seq,
        sim_ns: sim_ms * MS,
        grant_ns: (sim_ms + 20) * MS,
        speed: 1.0,
    }
}

#[test]
fn on_the_sim_clock_latency_is_the_frames_age_on_ados_time() {
    let feed = SimFeed::new();
    let mut tap = SeiTap::new(Some(feed.clone()));
    assert_eq!(tap.clock(), "sim");
    let wall = 5_000_000 * MS;
    // Before the first tick there is no ADOS time: the marker is read, no sample.
    assert!(tap.take_sample(&cat(&[&we_sei(1, 1_000 * MS, 0), SLICE]), wall));
    assert_eq!(tap.payload().samples, 0);
    assert!(feed.ingest(&tick(1, 1_120), Instant::now()));
    // The wall-clock stamp is ignored at N x: only the sim age counts.
    let both = cat(&[
        &build_sei_nal(wall - 900 * MS),
        &we_sei(2, 1_100 * MS, 0),
        SLICE,
    ]);
    assert!(tap.take_sample(&both, wall));
    let p = tap.payload();
    assert_eq!(p.latency_ms, Some(20.0));
    assert_eq!(p.samples, 1);
    assert_eq!(p.clock, "sim");
    assert_eq!(p.sim_time_ns, Some(1_100 * MS));
    // A frame ADOS time has not reached yet (inside one grant) is no sample.
    assert!(tap.take_sample(&cat(&[&we_sei(3, 1_140 * MS, 0), SLICE]), wall));
    assert_eq!(tap.payload().samples, 0);
    // No marker at all: the bytes are kept for the next read.
    assert!(!tap.take_sample(SLICE, wall));
}

#[test]
fn on_wall_time_the_latency_stamp_stays_the_reading() {
    let mut tap = SeiTap::new(None);
    assert_eq!(tap.clock(), "wall");
    let wall = 5_000_000 * MS;
    let s = cat(&[
        &we_sei(5, 1_000 * MS, 0),
        &build_sei_nal(wall - 40 * MS),
        SLICE,
    ]);
    assert!(tap.take_sample(&s, wall));
    let p = tap.payload();
    assert_eq!(p.clock, "wall");
    assert_eq!(p.samples, 1);
    assert_eq!(p.latency_ms, Some(40.0));
    // The newest simulated frame is still named.
    assert_eq!(p.sim_time_ns, Some(1_000 * MS));
    // A simulated frame alone gives no wall reading, nor does a future stamp.
    assert!(tap.take_sample(&cat(&[&we_sei(6, 1_100 * MS, 0), SLICE]), wall));
    assert!(tap.take_sample(&cat(&[&build_sei_nal(wall + MS), SLICE]), wall));
    assert_eq!(tap.payload().samples, 0);
}

#[test]
fn the_ewma_smooths_and_the_payload_rounds() {
    let mut tap = SeiTap::new(None);
    let wall = 5_000_000 * MS;
    tap.take_sample(&build_sei_nal(wall - 10 * MS), wall);
    tap.take_sample(&build_sei_nal(wall - 20_123_456), wall);
    let p = tap.payload();
    assert_eq!(p.latency_ms, Some(20.12));
    // 0.25 * 20.123456 + 0.75 * 10.
    assert_eq!(p.latency_ewma_ms, Some(12.53));
    assert_eq!(p.samples, 2);
    assert_eq!(
        serde_json::to_value(&p).unwrap(),
        serde_json::json!({
            "latency_ms": 20.12, "latency_ewma_ms": 12.53, "samples": 2,
            "source": "sei", "clock": "wall", "sim_time_ns": null,
        })
    );
}

/// A session reads the tap ffmpeg's stdout to its end and writes the file the
/// latency route reads.
#[tokio::test]
async fn a_session_writes_the_latency_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("lcd-latency.json");
    // The first marker flushes once the interval has passed since the start.
    let (mut tx, rx) = tokio::io::duplex(1024);
    let session = tokio::spawn(run(rx, SeiTap::new(None), out.clone()));
    tokio::time::sleep(PERSIST_INTERVAL + Duration::from_millis(50)).await;
    let bytes = cat(&[&build_sei_nal(crate::sei::wall_clock_ns() - 30 * MS), SLICE]);
    tokio::io::AsyncWriteExt::write_all(&mut tx, &bytes)
        .await
        .unwrap();
    drop(tx);
    session.await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(body["source"], "sei");
    assert_eq!(body["clock"], "wall");
    assert_eq!(body["samples"], 1);
    let ms = body["latency_ms"].as_f64().unwrap();
    assert!((30.0..1_000.0).contains(&ms), "{ms}");
}

#[test]
fn the_tap_reads_main_as_its_input() {
    let uri = "rtsp://127.0.0.1:8554/main";
    let args = sei_tap_args(uri);
    let at = args.iter().position(|a| a == "-i").unwrap();
    assert_eq!(args[at + 1], uri);
    assert_eq!(args.last().map(String::as_str), Some("pipe:1"));
}
