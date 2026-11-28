//! Property tests: MAVLink frame boundaries and the MSP codec never panic on
//! arbitrary bytes, and frames round-trip through their wire form.

use ados_protocol::mavlink::{
    frame_total_len, is_signed, msg_id, payload, sys_comp, Frames, SIGNATURE_LEN, STX_V1, STX_V2,
};
use ados_protocol::msp::{decode_frame, encode_v1, encode_v2_flagged, DIR_FROM_FC};
use proptest::prelude::*;

/// A MAVLink frame with a given header and arbitrary payload, checksum and
/// signature bytes (nothing here reads them).
#[derive(Debug, Clone)]
struct Wire {
    bytes: Vec<u8>,
    sys: u8,
    comp: u8,
    id: u32,
    signed: bool,
    payload_len: usize,
}

fn mavlink_frame() -> impl Strategy<Value = Wire> {
    (
        any::<bool>(),
        any::<bool>(),
        any::<u8>(),
        any::<u8>(),
        0u32..0x0100_0000,
        prop::collection::vec(any::<u8>(), 0..=255),
        any::<[u8; 2 + SIGNATURE_LEN]>(),
    )
        .prop_map(|(v2, signed, sys, comp, id, body, tail)| {
            let len = body.len() as u8;
            let mut bytes = if v2 {
                let mut b = vec![STX_V2, len, u8::from(signed), 0, 0, sys, comp];
                b.extend_from_slice(&id.to_le_bytes()[..3]);
                b
            } else {
                vec![STX_V1, len, 0, sys, comp, id as u8]
            };
            bytes.extend_from_slice(&body);
            let signed = v2 && signed;
            bytes.extend_from_slice(&tail[..if signed { tail.len() } else { 2 }]);
            Wire {
                bytes,
                sys,
                comp,
                id: if v2 { id } else { id & 0xFF },
                signed,
                payload_len: body.len(),
            }
        })
}

proptest! {
    #[test]
    fn header_fields_read_back(f in mavlink_frame()) {
        let b = &f.bytes;
        prop_assert_eq!(frame_total_len(b), Some(b.len()));
        prop_assert_eq!(msg_id(b), Some(f.id));
        prop_assert_eq!(sys_comp(b), Some((f.sys, f.comp)));
        prop_assert_eq!(is_signed(b), f.signed);
        prop_assert_eq!(payload(b).map(<[u8]>::len), Some(f.payload_len));
    }

    /// Back-to-back frames split into exactly themselves, and a scanning
    /// walk finds them past leading junk.
    #[test]
    fn frames_split_a_stream(
        frames in prop::collection::vec(mavlink_frame(), 0..6),
        junk in prop::collection::vec(any::<u8>().prop_filter("not a magic", |b| *b != STX_V1 && *b != STX_V2), 0..20),
    ) {
        let stream: Vec<u8> = frames.iter().flat_map(|f| f.bytes.clone()).collect();
        let want: Vec<&[u8]> = frames.iter().map(|f| &f.bytes[..]).collect();
        let mut strict = Frames::new(&stream);
        prop_assert_eq!(strict.by_ref().collect::<Vec<_>>(), want.clone());
        prop_assert!(strict.rest().is_empty());

        let mut prefixed = junk.clone();
        prefixed.extend_from_slice(&stream);
        let scanning: Vec<&[u8]> = Frames::scanning(&prefixed).collect();
        prop_assert_eq!(scanning, want);
        if !junk.is_empty() {
            prop_assert_eq!(Frames::new(&prefixed).count(), 0);
        }
    }

    #[test]
    fn frames_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..600)) {
        let mut strict = Frames::new(&bytes);
        let mut at = 0;
        for f in strict.by_ref() {
            prop_assert_eq!(f, &bytes[at..at + f.len()]);
            prop_assert_eq!(frame_total_len(f), Some(f.len()));
            at += f.len();
        }
        prop_assert_eq!(strict.consumed(), at);
        let mut scanning = Frames::scanning(&bytes);
        for f in scanning.by_ref() {
            prop_assert_eq!(frame_total_len(f), Some(f.len()));
        }
        prop_assert_eq!(scanning.consumed() + scanning.rest().len(), bytes.len());
    }

    #[test]
    fn msp_v1_round_trips(cmd in any::<u8>(), body in prop::collection::vec(any::<u8>(), 0..=255)) {
        let bytes = encode_v1(u16::from(cmd), &body).unwrap();
        let (frame, used) = decode_frame(&bytes).unwrap();
        prop_assert_eq!(used, bytes.len());
        prop_assert_eq!((frame.cmd, frame.payload, frame.version), (u16::from(cmd), body, 1));
    }

    #[test]
    fn msp_v2_round_trips(flag in any::<u8>(), cmd in any::<u16>(), body in prop::collection::vec(any::<u8>(), 0..600)) {
        let bytes = encode_v2_flagged(flag, cmd, &body);
        let (frame, used) = decode_frame(&bytes).unwrap();
        prop_assert_eq!(used, bytes.len());
        prop_assert_eq!((frame.cmd, frame.payload, frame.version), (cmd, body, 2));
    }

    /// Arbitrary bytes: a decoded frame re-encodes to the bytes it came from.
    #[test]
    fn msp_decode_never_panics(
        bytes in prop::collection::vec(any::<u8>(), 0..300),
        header in prop::sample::select(vec![&b"$M"[..], &b"$X"[..], &b""[..]]),
    ) {
        let mut input = header.to_vec();
        input.extend_from_slice(&bytes);
        if let Ok((frame, used)) = decode_frame(&input) {
            let mut again = if frame.version == 1 {
                encode_v1(frame.cmd, &frame.payload).unwrap()
            } else {
                encode_v2_flagged(input[3], frame.cmd, &frame.payload)
            };
            again[2] = frame.dir;
            prop_assert_eq!(again, input[..used].to_vec());
        }
    }

    /// A response frame is decoded with its direction byte kept.
    #[test]
    fn msp_response_direction_survives(cmd in any::<u16>(), body in prop::collection::vec(any::<u8>(), 0..40)) {
        let mut bytes = encode_v2_flagged(0, cmd, &body);
        bytes[2] = DIR_FROM_FC;
        prop_assert_eq!(decode_frame(&bytes).unwrap().0.dir, DIR_FROM_FC);
    }
}
