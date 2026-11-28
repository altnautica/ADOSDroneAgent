//! The MSP decoder and the router's streaming MSP response sniffer over
//! arbitrary bytes.

#![no_main]

use ados_protocol::msp::{decode_frame, encode_v1, encode_v2_flagged};
use libfuzzer_sys::fuzz_target;

// The sniffer is crate-private to the router; its source depends only on
// `ados_protocol::msp`, so the target compiles that file directly.
#[path = "../../crates/ados-mavlink-router/src/connection/msp_armed.rs"]
#[allow(dead_code)]
mod msp_armed;

use msp_armed::{armed_from_frame, MspResponseSniffer};

fn sniff(chunks: &[&[u8]]) -> Vec<(u16, Vec<u8>)> {
    let mut sniffer = MspResponseSniffer::default();
    let mut out = Vec::new();
    for chunk in chunks {
        sniffer.feed(chunk, |cmd, payload| {
            let _ = armed_from_frame("inav", cmd, payload);
            let _ = armed_from_frame("betaflight", cmd, payload);
            out.push((cmd, payload.to_vec()));
        });
    }
    out
}

fuzz_target!(|data: &[u8]| {
    if let Ok((frame, used)) = decode_frame(data) {
        assert!(used <= data.len());
        // Re-encode with the wire direction and flag byte restored.
        let mut again = if frame.version == 1 {
            encode_v1(frame.cmd, &frame.payload).expect("a decoded v1 frame re-encodes")
        } else {
            encode_v2_flagged(data[3], frame.cmd, &frame.payload)
        };
        again[2] = frame.dir;
        assert_eq!(&again[..], &data[..used]);
    }

    // One feed and two feeds split anywhere emit the same responses.
    let cut = data.first().map_or(0, |&b| usize::from(b) % (data.len() + 1));
    assert_eq!(sniff(&[data]), sniff(&[&data[..cut], &data[cut..]]));
});
