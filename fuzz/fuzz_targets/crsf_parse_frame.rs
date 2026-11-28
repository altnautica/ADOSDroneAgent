//! CRSF frames and the stream parser over arbitrary bytes.

#![no_main]

use ados_crsf_codec::frame::{build_frame, crc8_dvb_s2, parse_frame, Parser, RawFrame};
use ados_crsf_codec::params::{ParameterRead, ParameterSettingsEntry, ParameterWrite};
use ados_crsf_codec::telemetry::{build_telemetry_frame, decode_telemetry};
use libfuzzer_sys::fuzz_target;

/// A typed decode of a valid frame re-encodes to a frame that decodes the same.
fn check_typed(frame: &RawFrame) {
    if let Some(Ok(t)) = decode_telemetry(frame) {
        let bytes = build_telemetry_frame(frame.sync, &t).expect("decoded telemetry re-encodes");
        let (again, _) = parse_frame(&bytes).expect("rebuilt telemetry frame parses");
        assert_eq!(decode_telemetry(&again), Some(Ok(t)));
    }
    if let Ok(p) = ParameterRead::decode(&frame.payload) {
        assert_eq!(ParameterRead::decode(&p.encode_payload()), Ok(p));
    }
    if let Ok(p) = ParameterWrite::decode(&frame.payload) {
        assert_eq!(ParameterWrite::decode(&p.encode_payload()).as_ref(), Ok(&p));
    }
    if let Ok(p) = ParameterSettingsEntry::decode(&frame.payload) {
        assert_eq!(ParameterSettingsEntry::decode(&p.encode_payload()).as_ref(), Ok(&p));
    }
}

fuzz_target!(|data: &[u8]| {
    // The codec's CRC-8/DVB-S2 and the MSP one compute the same function.
    assert_eq!(crc8_dvb_s2(data), ados_protocol::msp::crc8_dvb_s2_buf(data));

    if let Ok((frame, used)) = parse_frame(data) {
        assert!(used <= data.len());
        let rebuilt = build_frame(frame.sync, frame.frame_type, &frame.payload)
            .expect("a parsed payload fits a frame");
        assert_eq!(&rebuilt[..], &data[..used]);
        check_typed(&frame);
    }

    // One push and two pushes split anywhere yield the same frames and counts.
    let mut whole = Parser::new();
    let all = whole.push(data);
    for frame in &all {
        assert!(parse_frame(&build_frame(frame.sync, frame.frame_type, &frame.payload).unwrap()).is_ok());
    }
    let cut = data.first().map_or(0, |&b| usize::from(b) % (data.len() + 1));
    let mut split = Parser::new();
    let mut parts = split.push(&data[..cut]);
    parts.extend(split.push(&data[cut..]));
    assert_eq!(all, parts);
    assert_eq!(
        (whole.frames_ok, whole.crc_errors, whole.resync_bytes),
        (split.frames_ok, split.crc_errors, split.resync_bytes)
    );
});
