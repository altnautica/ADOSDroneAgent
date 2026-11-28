//! Property tests: the receiver stream splitter never panics on arbitrary
//! bytes, does not depend on where reads end, and recovers every frame of a
//! mixed UBX, NMEA and RTCM3 stream.

use ados_positioning::stream::{ubx_frame, Frame, Splitter};
use proptest::prelude::*;

fn nmea(body: &str) -> String {
    let ck = body.bytes().fold(0u8, |acc, c| acc ^ c);
    format!("${body}*{ck:02X}")
}

/// One frame and its wire bytes.
fn frame() -> impl Strategy<Value = (Frame, Vec<u8>)> {
    prop_oneof![
        (
            any::<u8>(),
            any::<u8>(),
            prop::collection::vec(any::<u8>(), 0..200)
        )
            .prop_map(|(class, id, payload)| {
                let bytes = ubx_frame(class, id, &payload);
                (Frame::Ubx { class, id, payload }, bytes)
            }),
        "[A-Z]{5}(,[A-Za-z0-9.]{0,9}){0,8}".prop_map(|body| {
            let line = nmea(&body);
            let bytes = format!("{line}\r\n").into_bytes();
            (Frame::Nmea(line), bytes)
        }),
        prop::collection::vec(any::<u8>(), 0..300).prop_map(|p| {
            let bytes = ados_rtcm::encode_rtcm3(&p);
            (Frame::Rtcm(bytes.clone()), bytes)
        }),
    ]
}

fn push_in_pieces(bytes: &[u8], cuts: &[prop::sample::Index]) -> (Vec<Frame>, Splitter) {
    let mut at: Vec<usize> = cuts.iter().map(|i| i.index(bytes.len() + 1)).collect();
    at.sort_unstable();
    let mut splitter = Splitter::new();
    let mut out = Vec::new();
    let mut start = 0;
    for end in at.into_iter().chain([bytes.len()]) {
        out.extend(splitter.push(&bytes[start..end]));
        start = end;
    }
    (out, splitter)
}

proptest! {
    /// Arbitrary bytes, biased toward frame starts: the same frames and
    /// garbage count however the reads are cut.
    #[test]
    fn splitter_is_independent_of_chunking(
        bytes in prop::collection::vec(
            prop_oneof![Just(0xB5u8), Just(0x62), Just(b'$'), Just(b'\n'), Just(0xD3), any::<u8>()],
            0..2000,
        ),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..6),
    ) {
        let mut whole = Splitter::new();
        let all = whole.push(&bytes);
        let (parts, split) = push_in_pieces(&bytes, &cuts);
        prop_assert_eq!(all, parts);
        prop_assert_eq!(whole.garbage(), split.garbage());
    }

    /// A clean mixed stream in arbitrary pieces yields every frame in order.
    #[test]
    fn splitter_recovers_a_mixed_stream(
        frames in prop::collection::vec(frame(), 0..8),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..8),
    ) {
        let stream: Vec<u8> = frames.iter().flat_map(|(_, b)| b.clone()).collect();
        let want: Vec<Frame> = frames.into_iter().map(|(f, _)| f).collect();
        let (got, splitter) = push_in_pieces(&stream, &cuts);
        prop_assert_eq!(got, want);
        prop_assert_eq!(splitter.garbage(), 0);
    }

    /// Junk that starts no frame, between frames, is counted and skipped.
    #[test]
    fn splitter_resyncs_past_junk(
        frames in prop::collection::vec(
            (frame(), prop::collection::vec(any::<u8>().prop_filter("not a frame start", |b| !matches!(b, 0xB5 | b'$' | 0xD3)), 0..30)),
            0..6,
        ),
    ) {
        let mut stream = Vec::new();
        let mut junk_len = 0u64;
        for ((_, bytes), junk) in &frames {
            stream.extend_from_slice(junk);
            stream.extend_from_slice(bytes);
            junk_len += junk.len() as u64;
        }
        let want: Vec<Frame> = frames.into_iter().map(|((f, _), _)| f).collect();
        let mut splitter = Splitter::new();
        prop_assert_eq!(splitter.push(&stream), want);
        prop_assert_eq!(splitter.garbage(), junk_len);
    }
}
