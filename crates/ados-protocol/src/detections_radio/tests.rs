use super::*;
use crate::aux_mux::{self, AuxChannel};
use crate::framebus::{BoundingBox, Detection, LockState, TrackState};

const EPOCH: u16 = 0xBEEF;

fn detection(label: &str, confidence: f32) -> Detection {
    Detection {
        bbox: Some(BoundingBox {
            x: 320.0,
            y: 180.0,
            width: 640.0,
            height: 360.0,
        }),
        class_label: label.into(),
        confidence,
        track_id: None,
        assoc_confidence: None,
        lock_state: None,
        attributes: None,
        mask: None,
        keypoints: None,
        depth: None,
        world_pos: None,
        track_state: None,
        appearance_id: None,
    }
}

fn batch(detections: Vec<Detection>) -> DetectionBatch {
    DetectionBatch {
        v: VISION_DETECTION_VERSION,
        model_id: "det".into(),
        camera_id: "main".into(),
        frame_id: 42,
        ts_ms: 0x0102_0304,
        ts_sensor_ms: None,
        camera_pose: None,
        frame_width: 1280,
        frame_height: 720,
        crop_window: None,
        detections,
    }
}

/// The one-box batch the golden bytes describe.
fn golden_batch() -> DetectionBatch {
    batch(vec![Detection {
        track_id: Some(7),
        track_state: Some(TrackState::Confirmed),
        lock_state: Some(LockState::Locked),
        ..detection("person", 0.8)
    }])
}

#[rustfmt::skip]
const GOLDEN_BOXES: [u8; 32] = [
    1, 0, 1, 0,                 // version, source, count, kind
    0x04, 0x03, 0x02, 0x01,     // frame time
    1, 0,                       // sequence
    0x00, 0x05,                 // 1280
    0xD0, 0x02,                 // 720
    0xEF, 0xBE,                 // epoch
    0x00, 0x40, 0x00, 0x40,     // x, y = a quarter
    0x00, 0x80, 0x00, 0x80,     // w, h = a half
    7, 0, 0, 0,                 // track
    0, 204, 0b0110, 0,          // class, confidence, state, reserved
];

#[rustfmt::skip]
const GOLDEN_CLASSES: [u8; 24] = [
    1, 0, 1, 1,  0, 0, 0, 0,  0, 0,  0, 0,  0, 0,  0xEF, 0xBE,
    0, 6, b'p', b'e', b'r', b's', b'o', b'n',
];

#[rustfmt::skip]
const GOLDEN_SOURCE: [u8; 27] = [
    1, 0, 2, 2,  0, 0, 0, 0,  0, 0,  0, 0,  0, 0,  0xEF, 0xBE,
    0, 4, b'm', b'a', b'i', b'n',
    1, 3, b'd', b'e', b't',
];

#[test]
fn the_encoded_bytes_are_pinned() {
    let mut enc = RadioEncoder::new(EPOCH);
    assert_eq!(enc.encode(&golden_batch()).unwrap(), GOLDEN_BOXES);
    assert!(enc.take_tables_changed());
    assert!(!enc.take_tables_changed());
    assert_eq!(
        enc.tables(),
        [GOLDEN_SOURCE.to_vec(), GOLDEN_CLASSES.to_vec()]
    );
}

#[test]
fn the_pinned_bytes_decode_to_the_batch_a_drone_serves_itself() {
    let mut dec = RadioDecoder::new();
    assert_eq!(dec.accept(&GOLDEN_SOURCE), Ok(None));
    assert_eq!(dec.accept(&GOLDEN_CLASSES), Ok(None));
    let got = dec.accept(&GOLDEN_BOXES).unwrap().expect("a batch");

    let sent = golden_batch();
    let (g, s) = (&got.detections[0], &sent.detections[0]);
    let (gb, sb) = (g.bbox.unwrap(), s.bbox.unwrap());
    for (a, b) in [
        (gb.x, sb.x),
        (gb.y, sb.y),
        (gb.width, sb.width),
        (gb.height, sb.height),
    ] {
        assert!((a - b).abs() < 0.02, "{a} vs {b}");
    }
    assert!((g.confidence - s.confidence).abs() < 0.002);
    // Everything else is the sent batch, but for the frame id, which the radio
    // replaces with its own sequence.
    let expected = DetectionBatch {
        frame_id: 1,
        detections: vec![Detection {
            bbox: g.bbox,
            confidence: g.confidence,
            ..s.clone()
        }],
        ..sent.clone()
    };
    assert_eq!(got, expected);

    // The JSON a consumer reads carries the same keys as the drone's own.
    let keys = |b: &DetectionBatch| {
        let v = serde_json::to_value(b).unwrap();
        let of = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        (of(&v), of(&v["detections"][0]))
    };
    assert_eq!(keys(&got), keys(&sent));
}

#[test]
fn a_fuller_batch_keeps_the_most_confident_boxes_and_still_fits_the_lane() {
    let boxes = (0..200u32)
        .map(|i| Detection {
            track_id: Some(u64::from(i) + 1),
            ..detection("person", i as f32 / 200.0)
        })
        .collect();
    let datagram = RadioEncoder::new(EPOCH).encode(&batch(boxes)).unwrap();
    assert_eq!(MAX_BOXES, 74);
    assert_eq!(datagram.len(), AUX_MAX_PAYLOAD);
    assert!(aux_mux::encode(AuxChannel::Detections, &datagram).is_some());

    let got = RadioDecoder::new().accept(&datagram).unwrap().unwrap();
    let tracks: Vec<u64> = got.detections.iter().filter_map(|d| d.track_id).collect();
    assert_eq!(tracks, (127..=200).rev().collect::<Vec<u64>>());
}

#[test]
fn ten_boxes_cost_182_bytes_on_the_lane() {
    let datagram = RadioEncoder::new(EPOCH)
        .encode(&batch(vec![detection("person", 0.5); 10]))
        .unwrap();
    let framed = aux_mux::encode(AuxChannel::Detections, &datagram).unwrap();
    assert_eq!(framed.len(), 182);
}

#[test]
fn a_damaged_datagram_is_refused_and_leaves_the_tables_alone() {
    let mut dec = RadioDecoder::new();
    dec.accept(&GOLDEN_SOURCE).unwrap();
    dec.accept(&GOLDEN_CLASSES).unwrap();

    for whole in [&GOLDEN_BOXES[..], &GOLDEN_CLASSES, &GOLDEN_SOURCE] {
        for len in 0..whole.len() {
            assert!(dec.accept(&whole[..len]).is_err(), "cut to {len}");
        }
        let mut long = whole.to_vec();
        long.push(0);
        assert!(dec.accept(&long).is_err());
    }
    let changed = |bytes: &[u8], at: usize, v: u8| {
        let mut b = bytes.to_vec();
        b[at] = v;
        b
    };
    assert_eq!(
        dec.accept(&changed(&GOLDEN_BOXES, 0, 2)),
        Err(RadioDetectionsError::Version(2))
    );
    assert_eq!(
        dec.accept(&changed(&GOLDEN_BOXES, 3, 9)),
        Err(RadioDetectionsError::Kind(9))
    );
    assert_eq!(
        dec.accept(&changed(&GOLDEN_BOXES, 2, 255)),
        Err(RadioDetectionsError::Length(255))
    );
    // A refused datagram of another epoch must not clear what is held.
    let mut foreign = changed(&GOLDEN_CLASSES, 18, 0xFF);
    foreign[14] = 0;
    assert_eq!(dec.accept(&foreign), Err(RadioDetectionsError::Name));

    let got = dec.accept(&GOLDEN_BOXES).unwrap().unwrap();
    assert_eq!(got.detections[0].class_label, "person");
    assert_eq!(got.camera_id, "main");
}

#[test]
fn arbitrary_bytes_never_panic() {
    // Every kind and count over a body of varying length and content.
    let mut dec = RadioDecoder::new();
    for seed in 0..20_000u32 {
        let len = (seed % 90) as usize;
        let mut bytes: Vec<u8> = (0..len as u32)
            .map(|i| (seed.wrapping_mul(2_654_435_761).wrapping_add(i * 97) >> 7) as u8)
            .collect();
        if let Some(v) = bytes.first_mut() {
            *v = DETECTIONS_RADIO_VERSION;
        }
        if let Some(kind) = bytes.get_mut(3) {
            *kind %= 4;
        }
        let _ = dec.accept(&bytes);
    }
}

#[test]
fn a_long_class_table_is_split_and_reassembled_in_any_order() {
    let labels: Vec<String> = (0..120).map(|i| format!("class number {i:03}")).collect();
    let mut enc = RadioEncoder::new(EPOCH);
    // Two batches, so every label's own box fits.
    let sent: Vec<Vec<u8>> = labels
        .chunks(60)
        .map(|c| {
            enc.encode(&batch(c.iter().map(|l| detection(l, 0.5)).collect()))
                .unwrap()
        })
        .collect();
    let mut tables = enc.tables();
    assert!(tables.len() > 2, "the class table takes several datagrams");
    assert!(tables.iter().all(|t| t.len() <= AUX_MAX_PAYLOAD));

    tables.reverse();
    let mut dec = RadioDecoder::new();
    for t in &tables {
        assert_eq!(dec.accept(t), Ok(None));
    }
    let got: Vec<String> = sent
        .iter()
        .flat_map(|d| dec.accept(d).unwrap().unwrap().detections)
        .map(|d| d.class_label)
        .collect();
    assert_eq!(got, labels);
}

#[test]
fn an_index_is_its_own_label_until_the_table_arrives() {
    let mut enc = RadioEncoder::new(EPOCH);
    let first = enc
        .encode(&batch(vec![
            detection("person", 0.9),
            detection("car", 0.8),
        ]))
        .unwrap();
    let mut dec = RadioDecoder::new();
    let got = dec.accept(&first).unwrap().unwrap();
    let labels = |b: &DetectionBatch| {
        b.detections
            .iter()
            .map(|d| d.class_label.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(&got), ["0", "1"]);
    assert_eq!((got.camera_id.as_str(), got.model_id.as_str()), ("0", ""));

    for t in enc.tables() {
        dec.accept(&t).unwrap();
    }
    let second = enc
        .encode(&batch(vec![
            detection("person", 0.9),
            detection("car", 0.8),
        ]))
        .unwrap();
    let got = dec.accept(&second).unwrap().unwrap();
    assert_eq!(labels(&got), ["person", "car"]);
    assert_eq!(got.camera_id, "main");
}

#[test]
fn a_restarted_drone_is_never_read_with_its_old_names() {
    let mut dec = RadioDecoder::new();
    let mut old = RadioEncoder::new(1);
    old.encode(&batch(vec![detection("person", 0.9)])).unwrap();
    for t in old.tables() {
        dec.accept(&t).unwrap();
    }
    // Index 0 is now a car, and the new table was lost on the way.
    let after = RadioEncoder::new(2)
        .encode(&batch(vec![detection("car", 0.9)]))
        .unwrap();
    let got = dec.accept(&after).unwrap().unwrap();
    assert_eq!(got.detections[0].class_label, "0");
}

#[test]
fn a_reordered_or_repeated_datagram_never_replaces_a_newer_one() {
    let mut enc = RadioEncoder::new(EPOCH);
    let first = enc.encode(&golden_batch()).unwrap();
    let second = enc.encode(&golden_batch()).unwrap();
    let mut dec = RadioDecoder::new();
    assert!(dec.accept(&second).unwrap().is_some());
    assert_eq!(dec.accept(&first), Ok(None));
    assert_eq!(dec.accept(&second), Ok(None));
    assert!(dec
        .accept(&enc.encode(&golden_batch()).unwrap())
        .unwrap()
        .is_some());
}

#[test]
fn boxes_are_clipped_to_the_frame_and_unplaceable_ones_left_out() {
    let with_box = |x, y, width, height| Detection {
        bbox: Some(BoundingBox {
            x,
            y,
            width,
            height,
        }),
        ..detection("person", 0.5)
    };
    let sent = batch(vec![
        with_box(-100.0, 700.0, 200.0, 100.0),
        with_box(2000.0, 10.0, 50.0, 50.0),
        with_box(f32::NAN, 10.0, 50.0, 50.0),
        Detection {
            bbox: None,
            ..detection("person", 0.9)
        },
    ]);
    let datagram = RadioEncoder::new(EPOCH).encode(&sent).unwrap();
    let got = RadioDecoder::new().accept(&datagram).unwrap().unwrap();
    assert_eq!(got.detections.len(), 1);
    let b = got.detections[0].bbox.unwrap();
    assert_eq!(b.x, 0.0);
    assert!((b.width - 100.0).abs() < 0.02 && (b.height - 20.0).abs() < 0.02);

    // Without a frame size a pixel box has no place in the frame.
    let sizeless = DetectionBatch {
        frame_width: 0,
        ..golden_batch()
    };
    assert_eq!(RadioEncoder::new(EPOCH).encode(&sizeless), None);
}

#[test]
fn a_track_id_that_does_not_fit_is_none_rather_than_another_track() {
    let sent = batch(vec![Detection {
        track_id: Some(u64::from(u32::MAX) + 8),
        ..detection("person", 0.5)
    }]);
    let datagram = RadioEncoder::new(EPOCH).encode(&sent).unwrap();
    let got = RadioDecoder::new().accept(&datagram).unwrap().unwrap();
    assert_eq!(got.detections[0].track_id, None);
}

#[test]
fn a_slot_batch_crosses_the_socket_and_another_batch_version_is_refused() {
    let sent = SlotBatch {
        slot: 3,
        batch: golden_batch(),
    };
    let bytes = sent.to_msgpack().unwrap();
    assert_eq!(SlotBatch::from_msgpack(&bytes).unwrap(), sent);

    let newer = SlotBatch {
        batch: DetectionBatch {
            v: VISION_DETECTION_VERSION + 1,
            ..golden_batch()
        },
        ..sent
    };
    assert!(SlotBatch::from_msgpack(&newer.to_msgpack().unwrap()).is_err());
}
