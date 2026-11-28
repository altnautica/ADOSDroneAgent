//! Property tests: the lane frame decoder never panics on arbitrary bytes,
//! and frames, beacons and status reports round-trip through their wire form.

use ados_lora_service::frame::{Beacon, Frame, Kind, Status, MAX_FRAME, MAX_MODE, MAX_PAYLOAD};
use proptest::prelude::*;

fn kind() -> impl Strategy<Value = Kind> {
    prop::sample::select(vec![Kind::Beacon, Kind::Status, Kind::Text])
}

proptest! {
    #[test]
    fn decode_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..80)) {
        if let Ok((frame, used)) = Frame::decode(&bytes) {
            prop_assert!(used <= bytes.len() && used <= MAX_FRAME);
            prop_assert_eq!(frame.encode().unwrap(), bytes[..used].to_vec());
        }
    }

    #[test]
    fn frame_round_trips(
        node_id in any::<u16>(),
        kind in kind(),
        payload in prop::collection::vec(any::<u8>(), 0..=MAX_PAYLOAD),
    ) {
        let frame = Frame { node_id, kind, payload };
        let bytes = frame.encode().unwrap();
        prop_assert_eq!(Frame::decode(&bytes), Ok((frame, bytes.len())));
    }

    /// A single flipped bit anywhere in a frame is caught.
    #[test]
    fn a_flipped_bit_is_rejected(
        node_id in any::<u16>(),
        payload in prop::collection::vec(any::<u8>(), 0..=MAX_PAYLOAD),
        bit in any::<prop::sample::Index>(),
    ) {
        let mut bytes = Frame { node_id, kind: Kind::Text, payload }.encode().unwrap();
        let bit = bit.index(bytes.len() * 8);
        bytes[bit / 8] ^= 1 << (bit % 8);
        prop_assert!(Frame::decode(&bytes).is_err());
    }

    /// An encoder-made beacon decodes to itself (within the 1e-7 degree grid).
    #[test]
    fn beacon_round_trips(
        lat in -90_0000000i32..=90_0000000,
        lon in -180_0000000i32..=180_0000000,
        has_pos in any::<bool>(),
        alt in prop::option::of(-32767i16..=32767),
        battery_pct in prop::option::of(0u8..=100),
        mode in "[!-~]{0,12}",
    ) {
        let beacon = Beacon {
            position: has_pos.then(|| (f64::from(lat) / 1e7, f64::from(lon) / 1e7)),
            alt_m: alt.map(f64::from),
            battery_pct,
            mode,
        };
        let payload = beacon.to_payload();
        prop_assert!(payload.len() <= 12 + MAX_MODE);
        prop_assert_eq!(Beacon::from_payload(&payload), Ok(beacon));
    }

    /// Every payload the decoder accepts re-encodes to exactly its bytes.
    #[test]
    fn beacon_decode_encode_is_exact(
        lat in prop_oneof![Just(i32::MIN), any::<i32>()],
        lon in prop_oneof![Just(i32::MIN), any::<i32>()],
        alt in any::<i16>(),
        batt in prop_oneof![Just(0xFFu8), 0u8..=100, any::<u8>()],
        mode in prop::collection::vec(prop_oneof![0x21u8..=0x7E, any::<u8>()], 0..=MAX_MODE + 1),
        trailing in prop::collection::vec(any::<u8>(), 0..2),
    ) {
        let mut p = Vec::new();
        p.extend_from_slice(&lat.to_be_bytes());
        p.extend_from_slice(&lon.to_be_bytes());
        p.extend_from_slice(&alt.to_be_bytes());
        p.push(batt);
        p.push(mode.len() as u8);
        p.extend_from_slice(&mode);
        p.extend_from_slice(&trailing);
        let accepted = (lat == i32::MIN) == (lon == i32::MIN)
            && (batt <= 100 || batt == 0xFF)
            && mode.len() <= MAX_MODE
            && mode.iter().all(u8::is_ascii_graphic)
            && trailing.is_empty();
        match Beacon::from_payload(&p) {
            Ok(b) => {
                prop_assert!(accepted);
                prop_assert_eq!(b.to_payload(), p);
            }
            Err(_) => prop_assert!(!accepted),
        }
    }

    #[test]
    fn status_round_trips(p in prop::collection::vec(any::<u8>(), 0..8)) {
        if let Ok(s) = Status::from_payload(&p) {
            prop_assert_eq!(s.to_payload(), p[..4].to_vec());
            prop_assert_eq!(Status::from_payload(&s.to_payload()), Ok(s));
        }
    }
}
