//! Property tests: the frame parser never panics on arbitrary bytes, and every
//! codec round-trips through its wire form.

use ados_crsf_codec::channels::{pack_channels, unpack_channels, CHANNEL_COUNT, CHANNEL_RAW_MAX};
use ados_crsf_codec::frame::{
    build_frame, fixed_payload_size, parse_frame, Parser, RawFrame, ADDR_FLIGHT_CONTROLLER,
    ADDR_HANDSET, ADDR_TRANSMITTER_MODULE, MAX_PAYLOAD,
};
use ados_crsf_codec::params::{ParameterRead, ParameterSettingsEntry, ParameterWrite};
use ados_crsf_codec::telemetry::{build_telemetry_frame, decode_telemetry};
use proptest::prelude::*;

fn sync() -> impl Strategy<Value = u8> {
    prop::sample::select(vec![
        ADDR_FLIGHT_CONTROLLER,
        ADDR_TRANSMITTER_MODULE,
        ADDR_HANDSET,
    ])
}

/// A frame whose payload size suits its type.
fn raw_frame() -> impl Strategy<Value = RawFrame> {
    (sync(), any::<u8>()).prop_flat_map(|(sync, frame_type)| {
        let size = match fixed_payload_size(frame_type) {
            Some(n) => (n..=n).boxed(),
            None => (0..=MAX_PAYLOAD).boxed(),
        };
        size.prop_flat_map(move |n| prop::collection::vec(any::<u8>(), n))
            .prop_map(move |payload| RawFrame {
                sync,
                frame_type,
                payload,
            })
    })
}

fn wire(frame: &RawFrame) -> Vec<u8> {
    build_frame(frame.sync, frame.frame_type, &frame.payload).unwrap()
}

proptest! {
    #[test]
    fn parse_frame_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
        if let Ok((frame, used)) = parse_frame(&bytes) {
            prop_assert!(used <= bytes.len());
            prop_assert_eq!(wire(&frame), bytes[..used].to_vec());
        }
    }

    #[test]
    fn build_then_parse_round_trips(frame in raw_frame()) {
        let bytes = wire(&frame);
        prop_assert_eq!(parse_frame(&bytes), Ok((frame, bytes.len())));
    }

    /// The parser yields the same frames and counts however the stream is cut.
    #[test]
    fn parser_is_independent_of_chunking(
        bytes in prop::collection::vec(any::<u8>(), 0..400),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..6),
    ) {
        let mut whole = Parser::new();
        let all = whole.push(&bytes);
        let mut at: Vec<usize> = cuts.iter().map(|i| i.index(bytes.len() + 1)).collect();
        at.sort_unstable();
        let mut split = Parser::new();
        let mut parts = Vec::new();
        let mut start = 0;
        for end in at.into_iter().chain([bytes.len()]) {
            parts.extend(split.push(&bytes[start..end]));
            start = end;
        }
        prop_assert_eq!(all, parts);
        prop_assert_eq!(
            (whole.frames_ok, whole.crc_errors, whole.resync_bytes),
            (split.frames_ok, split.crc_errors, split.resync_bytes)
        );
    }

    /// Back-to-back valid frames, delivered one byte at a time, all come out.
    #[test]
    fn parser_recovers_every_frame_of_a_clean_stream(frames in prop::collection::vec(raw_frame(), 0..8)) {
        let stream: Vec<u8> = frames.iter().flat_map(wire).collect();
        let mut parser = Parser::new();
        let mut out = Vec::new();
        for b in &stream {
            out.extend(parser.push(std::slice::from_ref(b)));
        }
        prop_assert_eq!(out, frames);
        prop_assert_eq!(parser.crc_errors, 0);
    }

    #[test]
    fn channels_round_trip(channels in prop::array::uniform16(0..=CHANNEL_RAW_MAX)) {
        prop_assert_eq!(unpack_channels(&pack_channels(&channels)), channels);
        prop_assert_eq!(channels.len(), CHANNEL_COUNT);
    }

    /// decode -> encode always succeeds and decodes the same, for every
    /// telemetry type (a flight mode string included).
    #[test]
    fn telemetry_round_trips(frame in raw_frame()) {
        if let Some(Ok(t)) = decode_telemetry(&frame) {
            let bytes = build_telemetry_frame(frame.sync, &t).unwrap();
            let (again, _) = parse_frame(&bytes).unwrap();
            prop_assert_eq!(decode_telemetry(&again), Some(Ok(t)));
        }
    }

    #[test]
    fn params_round_trip(payload in prop::collection::vec(any::<u8>(), 0..=MAX_PAYLOAD)) {
        if let Ok(p) = ParameterRead::decode(&payload) {
            prop_assert_eq!(p.encode_payload().to_vec(), payload.clone());
        }
        if let Ok(p) = ParameterWrite::decode(&payload) {
            prop_assert_eq!(p.encode_payload(), payload.clone());
        }
        if let Ok(p) = ParameterSettingsEntry::decode(&payload) {
            prop_assert_eq!(p.encode_payload(), payload.clone());
        }
    }
}
