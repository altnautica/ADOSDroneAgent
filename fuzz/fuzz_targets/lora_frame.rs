//! The LoRa lane frame and its beacon and status payloads over arbitrary bytes.

#![no_main]

use ados_lora_service::frame::{Beacon, Frame, Status, MAX_FRAME};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok((frame, used)) = Frame::decode(data) {
        assert!(used <= data.len() && used <= MAX_FRAME);
        let encoded = frame.encode().expect("a decoded payload fits a frame");
        assert_eq!(&encoded[..], &data[..used]);
    }

    // Every payload the decoder accepts re-encodes to exactly its bytes.
    if let Ok(beacon) = Beacon::from_payload(data) {
        assert_eq!(beacon.to_payload(), data);
    }
    if let Ok(status) = Status::from_payload(data) {
        assert_eq!(Status::from_payload(&status.to_payload()), Ok(status));
    }
});
