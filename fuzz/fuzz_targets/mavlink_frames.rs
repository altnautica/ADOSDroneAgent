//! MAVLink frame boundaries read from arbitrary bytes, strict and scanning.

#![no_main]

use ados_protocol::mavlink::{frame_total_len, is_stx, msg_id, payload, sys_comp, Frames};
use libfuzzer_sys::fuzz_target;

/// Every yielded frame is sized by its own header and its header fields read.
fn check_frame(frame: &[u8]) {
    assert!(is_stx(frame[0]));
    assert_eq!(frame_total_len(frame), Some(frame.len()));
    assert!(msg_id(frame).is_some());
    assert!(sys_comp(frame).is_some());
    assert!(payload(frame).is_some());
}

fuzz_target!(|data: &[u8]| {
    // Strict: frames are contiguous from the head; the rest is a non-frame
    // byte or a truncated frame.
    let mut strict = Frames::new(data);
    let mut at = 0;
    for frame in strict.by_ref() {
        check_frame(frame);
        assert_eq!(frame, &data[at..at + frame.len()]);
        at += frame.len();
    }
    assert_eq!(strict.consumed(), at);
    let rest = strict.rest();
    assert_eq!(rest, &data[at..]);
    assert!(frame_total_len(rest).is_none_or(|n| n > rest.len()));

    // Scanning: frames appear in order without overlap, and consumed plus
    // rest always covers the buffer.
    let mut scanning = Frames::scanning(data);
    let mut end = 0;
    for frame in scanning.by_ref() {
        check_frame(frame);
        let start = frame.as_ptr() as usize - data.as_ptr() as usize;
        assert!(start >= end);
        end = start + frame.len();
    }
    assert!(end <= scanning.consumed());
    assert_eq!(scanning.consumed() + scanning.rest().len(), data.len());
});
