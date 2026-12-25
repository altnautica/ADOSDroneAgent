use std::time::{Duration, Instant};

use super::*;
use crate::hop::{build_hop_announce, build_presence_beacon, derive_pair_key, HopTrigger};

fn key() -> [u8; 32] {
    derive_pair_key(Some(&[7u8; 64]))
}

fn local() -> LocalCaps {
    LocalCaps {
        widths: 0b0_1111,
        ldpc: true,
        stbc: true,
        max_nss: 2,
        hop_us: 2_400,
    }
}

fn sample() -> RadioCaps {
    RadioCaps::advertise(&local(), device_id_hash("drone-a"), 123_456_789)
}

#[test]
fn a_frame_round_trips_at_46_bytes() {
    let pkt = build_radio_caps(&sample(), &key());
    assert_eq!(pkt.len(), 46);
    assert_eq!(&pkt[0..4], b"ADRC");
    assert_eq!(parse_radio_caps(&pkt, &key()), Some(sample()));
}

#[test]
fn a_frame_under_another_key_or_tampered_is_refused() {
    let pkt = build_radio_caps(&sample(), &key());
    assert_eq!(parse_radio_caps(&pkt, &derive_pair_key(None)), None);
    let mut bad = pkt;
    bad[6] ^= 0x08;
    assert_eq!(parse_radio_caps(&bad, &key()), None);
    let mut v2 = pkt;
    v2[4] = 2;
    assert_eq!(parse_radio_caps(&v2, &key()), None);
}

#[test]
fn the_other_control_frames_never_parse_as_caps_and_caps_never_parse_as_them() {
    let k = key();
    let hop = build_hop_announce(500, 153, HopTrigger::Periodic, &k);
    let pres = build_presence_beacon("gs-1", false, 149, -50, 1, &k);
    assert_eq!(parse_radio_caps(&hop, &k), None);
    assert_eq!(parse_radio_caps(&pres, &k), None);
    let caps = build_radio_caps(&sample(), &k);
    assert!(!crate::hop::verify_hop_packet(&caps, &k));
    assert!(crate::hop::parse_presence_beacon(&caps, &k).is_none());
}

#[test]
fn a_pending_switch_carries_only_the_target_width() {
    let s = sample().switching_to(40);
    assert_eq!(s.flags & FLAG_SWITCH_PENDING, FLAG_SWITCH_PENDING);
    assert_eq!(s.widths, 0b0_1000);
    assert_eq!(s.pending_width(), Some(40));
    assert_eq!(sample().pending_width(), None);
    assert_eq!(sample().switching_to(30), sample());
}

#[test]
fn coding_needs_both_ends_and_a_fresh_peer() {
    let mut peer = sample();
    peer.stbc = false;
    assert_eq!(
        negotiate(&local(), Some(&peer), 40),
        LinkPhy {
            width_mhz: 40,
            ldpc: true,
            stbc: false
        }
    );
    assert_eq!(negotiate(&local(), None, 40), LinkPhy::BASELINE);
}

#[test]
fn the_exchange_drops_its_own_frames_and_ages_the_peer_out() {
    let x = CapsExchange::new("drone-a");
    let t0 = Instant::now();
    assert!(!x.observe(sample(), t0));
    assert_eq!(x.peer_fresh(t0), None);
    let mut peer = sample();
    peer.device_id_hash = device_id_hash("gs-1");
    assert!(x.observe(peer, t0));
    assert_eq!(x.peer_fresh(t0 + Duration::from_secs(5)), Some(peer));
    assert_eq!(x.peer_fresh(t0 + Duration::from_millis(5_001)), None);
}

#[test]
fn width_bits_map_both_ways() {
    assert_eq!(width_bit(5), Some(1));
    assert_eq!(width_bit(80), Some(16));
    assert_eq!(width_bit(30), None);
    assert_eq!(width_of_bit(0b0_0100), Some(20));
    assert_eq!(width_of_bit(0b0_0110), None);
    assert_eq!(width_of_bit(0), None);
}

#[test]
fn the_wire_version_is_the_registered_contract_version() {
    let c = ados_protocol::contracts::CONTRACTS
        .iter()
        .find(|c| c.id == "radio.caps")
        .expect("radio.caps is registered");
    assert_eq!(c.version, u16::from(RADIO_CAPS_VERSION));
}
