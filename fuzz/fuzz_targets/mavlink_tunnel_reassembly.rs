//! TUNNEL chunk parsing and bounded reassembly over arbitrary chunk sequences.
//!
//! The input is read as records: one length byte, then that many bytes of
//! chunk payload, then one byte of clock advance in milliseconds.

#![no_main]

use std::time::{Duration, Instant};

use ados_mavlink_tunnel::{Framing, PushOutcome, Reassembler, TUNNEL_PAYLOAD_CAP};
use libfuzzer_sys::fuzz_target;

const FRAMING: Framing = Framing {
    magic: [0x5A, 0x01],
};
const MAX_CHUNKS: usize = 8;
const MAX_BODY: usize = 600;

fuzz_target!(|data: &[u8]| {
    let mut reassembler = Reassembler::new(FRAMING, MAX_CHUNKS, MAX_BODY);
    let start = Instant::now();
    let mut now = start;
    let mut pushes = 0usize;
    let mut rest = data;
    while let Some((&len, tail)) = rest.split_first() {
        let len = usize::from(len) % (TUNNEL_PAYLOAD_CAP + 1);
        let take = len.min(tail.len());
        let (payload, tail) = tail.split_at(take);

        if let Some((header, body)) = FRAMING.parse_chunk(payload) {
            assert!(header.total > 0 && header.seq < header.total);
            if body.len() <= ados_mavlink_tunnel::MAX_CHUNK_DATA {
                let rebuilt = FRAMING.build_chunk(&header, body).expect("parsed chunk rebuilds");
                assert_eq!(FRAMING.parse_chunk(&rebuilt), Some((header, body)));
            }
        }

        match reassembler.push(payload, now) {
            PushOutcome::Complete(message) => assert!(message.body.len() <= MAX_BODY),
            PushOutcome::Ignored => assert!(FRAMING.parse_chunk(payload).is_none()),
            PushOutcome::Incomplete | PushOutcome::Rejected(_) => {}
        }
        pushes += 1;
        assert!(reassembler.in_flight() <= pushes);

        let (advance, tail) = tail.split_first().map_or((0, tail), |(&b, t)| (b, t));
        now += Duration::from_millis(u64::from(advance));
        reassembler.sweep(now, Duration::from_millis(500));
        rest = tail;
    }
    // A sweep one timeout past the last push frees every in-flight message:
    // a flood of partial messages cannot outlive the deadline.
    reassembler.sweep(now + Duration::from_secs(1), Duration::from_millis(500));
    assert_eq!(reassembler.in_flight(), 0);
});
