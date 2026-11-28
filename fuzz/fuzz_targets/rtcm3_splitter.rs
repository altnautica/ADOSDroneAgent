//! RTCM3 framing and the streaming splitter over arbitrary bytes.

#![no_main]

use ados_rtcm::{encode_rtcm3, frame_at, split_rtcm3, Head, Rtcm3Splitter, PREAMBLE};
use libfuzzer_sys::fuzz_target;

/// Longest RTCM3 frame: 3 header bytes, 1023 payload bytes, 3 CRC bytes.
const MAX_FRAME: usize = 1029;

fuzz_target!(|data: &[u8]| {
    match frame_at(data) {
        Head::Frame(len) => {
            assert!((6..=MAX_FRAME).contains(&len) && len <= data.len());
            // Re-encoding the payload gives back the frame byte for byte (a
            // frame never has reserved bits set).
            assert_eq!(&encode_rtcm3(&data[3..len - 3])[..], &data[..len]);
        }
        Head::Short => assert_eq!(data.first(), Some(&PREAMBLE)),
        Head::Invalid => {}
    }

    let whole = split_rtcm3(data);
    for frame in &whole {
        assert_eq!(frame_at(frame), Head::Frame(frame.len()));
    }

    // A stream split anywhere yields the frames of the one-shot split, and
    // never holds more than one frame's worth of bytes.
    let cut = data.first().map_or(0, |&b| usize::from(b) % (data.len() + 1));
    let mut splitter = Rtcm3Splitter::default();
    let mut streamed = splitter.push(&data[..cut]);
    assert!(splitter.pending() < MAX_FRAME);
    streamed.extend(splitter.push(&data[cut..]));
    assert!(splitter.pending() < MAX_FRAME);
    let whole: Vec<Vec<u8>> = whole.into_iter().map(<[u8]>::to_vec).collect();
    assert_eq!(whole, streamed);
});
