//! Property tests: chunking round-trips through reassembly in any delivery
//! order, and arbitrary chunk payloads never panic or exceed the bounds.

use std::time::{Duration, Instant};

use ados_mavlink_tunnel::{Framing, PushOutcome, Reassembler, MAX_CHUNK_DATA, TUNNEL_PAYLOAD_CAP};
use proptest::prelude::*;

const FRAMING: Framing = Framing {
    magic: [0x5A, 0x01],
};
const MAX_CHUNKS: usize = 8;
const MAX_BODY: usize = MAX_CHUNKS * MAX_CHUNK_DATA;

proptest! {
    /// Every chunk of a message, shuffled and with duplicates, reassembles to
    /// the original body exactly once.
    #[test]
    fn chunks_reassemble_in_any_order(
        request_id in any::<u32>(),
        is_response in any::<bool>(),
        is_error in any::<bool>(),
        body in prop::collection::vec(any::<u8>(), 0..=MAX_BODY),
        keys in prop::collection::vec(any::<u32>(), MAX_CHUNKS),
        dup in any::<prop::sample::Index>(),
    ) {
        let chunks = FRAMING
            .chunk_message(request_id, is_response, is_error, &body, MAX_CHUNKS)
            .unwrap();
        // Deliver in the order the random keys sort to.
        let mut keyed: Vec<(u32, Vec<u8>)> = keys.iter().copied().zip(chunks).collect();
        keyed.sort_by_key(|(k, _)| *k);
        let mut chunks: Vec<Vec<u8>> = keyed.into_iter().map(|(_, c)| c).collect();
        // Repeat one chunk right after itself. Not the last delivered one: a
        // repeat after completion opens a fresh partial (freed by the sweep).
        if chunks.len() > 1 {
            let at = dup.index(chunks.len() - 1);
            let copy = chunks[at].clone();
            chunks.insert(at + 1, copy);
        }

        let mut r = Reassembler::new(FRAMING, MAX_CHUNKS, MAX_BODY);
        let now = Instant::now();
        let mut completed = Vec::new();
        for c in &chunks {
            prop_assert!(c.len() <= TUNNEL_PAYLOAD_CAP);
            if let PushOutcome::Complete(m) = r.push(c, now) {
                completed.push(m);
            }
        }
        prop_assert_eq!(r.in_flight(), 0);
        prop_assert_eq!(completed.len(), 1);
        let m = &completed[0];
        prop_assert_eq!(&m.body, &body);
        prop_assert_eq!((m.request_id, m.is_response, m.is_error), (request_id, is_response, is_error));
    }

    /// Arbitrary payloads: no panic, completed bodies within the cap, every
    /// partial freed by a sweep past the timeout.
    #[test]
    fn arbitrary_chunks_stay_bounded(
        payloads in prop::collection::vec(
            prop_oneof![
                prop::collection::vec(any::<u8>(), 0..=TUNNEL_PAYLOAD_CAP),
                // Mostly well-formed headers with small ids and totals, so
                // the reassembly paths run, not just the magic check.
                (0u32..4, 0u16..10, 1u16..10, any::<u8>(), prop::collection::vec(any::<u8>(), 0..=MAX_CHUNK_DATA))
                    .prop_map(|(id, seq, total, flags, data)| {
                        let mut p = vec![0x5A, 0x01, 1, flags];
                        p.extend_from_slice(&id.to_le_bytes());
                        p.extend_from_slice(&seq.to_le_bytes());
                        p.extend_from_slice(&total.to_le_bytes());
                        p.extend_from_slice(&data);
                        p
                    }),
            ],
            0..40,
        ),
    ) {
        let mut r = Reassembler::new(FRAMING, MAX_CHUNKS, 300);
        let start = Instant::now();
        for (i, p) in payloads.iter().enumerate() {
            match r.push(p, start + Duration::from_millis(i as u64)) {
                PushOutcome::Complete(m) => prop_assert!(m.body.len() <= 300),
                PushOutcome::Ignored => prop_assert!(FRAMING.parse_chunk(p).is_none()),
                PushOutcome::Incomplete | PushOutcome::Rejected(_) => {}
            }
            prop_assert!(r.in_flight() <= i + 1);
        }
        r.sweep(start + Duration::from_secs(10), Duration::from_secs(1));
        prop_assert_eq!(r.in_flight(), 0);
    }

    #[test]
    fn parse_chunk_never_panics(payload in prop::collection::vec(any::<u8>(), 0..=TUNNEL_PAYLOAD_CAP)) {
        if let Some((header, data)) = FRAMING.parse_chunk(&payload) {
            prop_assert!(header.seq < header.total);
            prop_assert_eq!(data.len(), payload.len() - 12);
            if data.len() <= MAX_CHUNK_DATA {
                let rebuilt = FRAMING.build_chunk(&header, data).unwrap();
                prop_assert_eq!(FRAMING.parse_chunk(&rebuilt), Some((header, data)));
            }
        }
    }
}
