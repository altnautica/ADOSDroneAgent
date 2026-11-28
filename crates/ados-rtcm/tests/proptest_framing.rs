//! Property tests: RTCM3 framing never panics on arbitrary bytes, frames
//! round-trip, the streaming splitter stays bounded, and fragments carry the
//! message whole.

use ados_rtcm::{
    encode_rtcm3, frame_at, message_fragments, split_rtcm3, Fragmenter, Head, Rtcm3Splitter,
    FRAGMENT_LEN, MAX_MESSAGE_LEN,
};
use proptest::prelude::*;

/// Longest RTCM3 frame: 3 header bytes, 1023 payload bytes, 3 CRC bytes.
const MAX_FRAME: usize = 1029;

fn payload() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..300)
}

fn push_in_pieces(bytes: &[u8], cuts: &[prop::sample::Index]) -> (Vec<Vec<u8>>, Rtcm3Splitter) {
    let mut at: Vec<usize> = cuts.iter().map(|i| i.index(bytes.len() + 1)).collect();
    at.sort_unstable();
    let mut splitter = Rtcm3Splitter::default();
    let mut out = Vec::new();
    let mut start = 0;
    for end in at.into_iter().chain([bytes.len()]) {
        out.extend(splitter.push(&bytes[start..end]));
        start = end;
    }
    (out, splitter)
}

proptest! {
    #[test]
    fn encode_then_frame_at_round_trips(p in payload()) {
        let frame = encode_rtcm3(&p);
        prop_assert_eq!(frame_at(&frame), Head::Frame(frame.len()));
        prop_assert_eq!(&frame[3..frame.len() - 3], &p[..]);
        prop_assert_eq!(split_rtcm3(&frame), vec![&frame[..]]);
    }

    #[test]
    fn frame_at_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..1100)) {
        if let Head::Frame(len) = frame_at(&bytes) {
            prop_assert!(len <= bytes.len());
            let again = encode_rtcm3(&bytes[3..len - 3]);
            prop_assert_eq!(frame_at(&again), Head::Frame(len));
        }
    }

    /// Arbitrary bytes in arbitrary pieces: every frame is CRC-valid and the
    /// carried tail never reaches one maximum frame.
    #[test]
    fn splitter_stays_bounded(
        bytes in prop::collection::vec(prop_oneof![Just(0xD3u8), any::<u8>()], 0..3000),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..6),
    ) {
        let (frames, splitter) = push_in_pieces(&bytes, &cuts);
        for f in &frames {
            prop_assert_eq!(frame_at(f), Head::Frame(f.len()));
        }
        prop_assert!(splitter.pending() < MAX_FRAME);
        let whole: Vec<Vec<u8>> = split_rtcm3(&bytes).into_iter().map(<[u8]>::to_vec).collect();
        prop_assert_eq!(frames, whole);
    }

    /// Streams of whole frames, truncated frames, frames embedding frames
    /// and junk: a stream cut anywhere yields the one-shot split.
    #[test]
    fn streamed_split_matches_one_shot(
        parts in prop::collection::vec(
            (0u8..4, payload(), any::<prop::sample::Index>()).prop_map(|(kind, p, at)| {
                let f = encode_rtcm3(&p);
                match kind {
                    0 => f,
                    // A frame cut short: a truncated candidate.
                    1 => f[..at.index(f.len())].to_vec(),
                    // A frame whose payload carries a whole frame.
                    2 => {
                        let mut body = p[..at.index(p.len() + 1)].to_vec();
                        body.extend_from_slice(&f);
                        encode_rtcm3(&body)
                    }
                    _ => p,
                }
            }),
            0..6,
        ),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..6),
    ) {
        let stream: Vec<u8> = parts.concat();
        let (streamed, splitter) = push_in_pieces(&stream, &cuts);
        let whole: Vec<Vec<u8>> = split_rtcm3(&stream).into_iter().map(<[u8]>::to_vec).collect();
        prop_assert_eq!(streamed, whole);
        prop_assert!(splitter.pending() < MAX_FRAME);
    }

    /// Back-to-back frames with junk between them, delivered in arbitrary
    /// pieces, all come out in order.
    #[test]
    fn splitter_recovers_every_frame_between_junk(
        frames in prop::collection::vec((payload(), prop::collection::vec(0u8..0xD3, 0..20)), 0..6),
        cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..6),
    ) {
        let mut stream = Vec::new();
        let mut want = Vec::new();
        for (p, junk) in &frames {
            stream.extend_from_slice(junk);
            let f = encode_rtcm3(p);
            stream.extend_from_slice(&f);
            want.push(f);
        }
        let (got, splitter) = push_in_pieces(&stream, &cuts);
        prop_assert_eq!(got, want);
        prop_assert_eq!(splitter.pending(), 0);
    }

    #[test]
    fn fragments_carry_the_message(msg in prop::collection::vec(any::<u8>(), 0..=MAX_MESSAGE_LEN)) {
        let fragments = Fragmenter::default().fragment(&msg).unwrap();
        prop_assert_eq!(fragments.len(), message_fragments(msg.len()).unwrap());
        let joined: Vec<u8> = fragments
            .iter()
            .flat_map(|f| f.data[..usize::from(f.len)].iter().copied())
            .collect();
        prop_assert_eq!(joined, msg);
        prop_assert!(fragments.iter().all(|f| usize::from(f.len) <= FRAGMENT_LEN));
    }
}

/// A frame whose payload carries a whole CRC-valid frame resolves to the
/// inner frame, in the one-shot split and in a stream cut anywhere: the
/// outer preamble's span holds a whole frame, so it is abandoned as a stray.
/// The alternative (wait for the outer frame) would hold every frame behind
/// any truncated preamble for up to 1029 bytes.
#[test]
fn an_outer_frame_that_embeds_a_valid_frame_resolves_to_the_inner_one() {
    let inner = encode_rtcm3(&[0x3E, 0xD0, 0x00]);
    let mut body = vec![0x44];
    body.extend_from_slice(&inner);
    body.push(0x55);
    let outer = encode_rtcm3(&body);
    assert_eq!(split_rtcm3(&outer), vec![&inner[..]]);

    for cut in 0..=outer.len() {
        let mut splitter = Rtcm3Splitter::default();
        let mut got = splitter.push(&outer[..cut]);
        got.extend(splitter.push(&outer[cut..]));
        assert_eq!(got, vec![inner.clone()], "cut at {cut}");
        assert!(splitter.pending() < MAX_FRAME, "cut at {cut}");
    }
}
