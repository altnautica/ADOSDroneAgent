//! The mixed UBX / NMEA / RTCM3 receiver stream splitter over arbitrary bytes.

#![no_main]

use ados_positioning::stream::{ubx_frame, Frame, Splitter};
use libfuzzer_sys::fuzz_target;

/// Every emitted frame re-encodes to bytes the splitter reads back as itself.
fn check_frame(frame: &Frame) {
    let bytes = match frame {
        Frame::Ubx { class, id, payload } => ubx_frame(*class, *id, payload),
        // LF only: the sentence came out of a window that may have had no CR.
        Frame::Nmea(line) => format!("{line}\n").into_bytes(),
        Frame::Rtcm(bytes) => {
            assert_eq!(ados_rtcm::frame_at(bytes), ados_rtcm::Head::Frame(bytes.len()));
            bytes.clone()
        }
    };
    let mut again = Splitter::new();
    assert_eq!(again.push(&bytes), vec![frame.clone()]);
    assert_eq!(again.garbage(), 0);
}

fuzz_target!(|data: &[u8]| {
    let mut whole = Splitter::new();
    let all = whole.push(data);
    for frame in &all {
        check_frame(frame);
    }

    // One push and two pushes split anywhere yield the same frames and the
    // same garbage count.
    let cut = data.first().map_or(0, |&b| usize::from(b) % (data.len() + 1));
    let mut split = Splitter::new();
    let mut parts = split.push(&data[..cut]);
    parts.extend(split.push(&data[cut..]));
    assert_eq!(all, parts);
    assert_eq!(whole.garbage(), split.garbage());
});
