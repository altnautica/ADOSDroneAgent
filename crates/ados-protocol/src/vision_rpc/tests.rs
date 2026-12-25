use super::*;
use crate::framebus::VISION_DETECTION_VERSION;

#[test]
fn a_batch_of_an_unknown_version_is_refused_at_decode() {
    let batch = DetectionBatch {
        v: VISION_DETECTION_VERSION + 1,
        ts_sensor_ms: None,
        camera_pose: None,
        model_id: "m".into(),
        camera_id: "c".into(),
        frame_id: 1,
        ts_ms: 0,
        frame_width: 0,
        frame_height: 0,
        crop_window: None,
        detections: vec![],
    };
    let args = publish_detection_args(&batch).unwrap();
    assert!(matches!(
        decode_publish_detection(&args),
        Err(VisionArgsError::Decode { field: "batch", .. })
    ));
}

#[test]
fn designate_reads_integer_boxes_and_defaults_label_and_confidence() {
    // The control route builds this map from the operator's JSON pick,
    // where a whole-pixel box arrives as integers.
    let args = map(vec![
        ("camera_id", Value::from("cam-0")),
        (
            "bbox",
            map(vec![
                ("x", Value::from(10)),
                ("y", Value::from(20u64)),
                ("width", Value::from(30.5)),
                ("height", Value::from(40)),
            ]),
        ),
    ]);
    let d = decode_designate_track(&args).unwrap();
    assert_eq!(d.camera_id, "cam-0");
    assert_eq!(
        d.target.bbox,
        Some(BoundingBox {
            x: 10.0,
            y: 20.0,
            width: 30.5,
            height: 40.0
        })
    );
    assert_eq!(d.target.class_label, "");
    assert_eq!(d.target.confidence, 1.0);
}

#[test]
fn designate_without_a_box_is_refused_on_both_ends() {
    let args = map(vec![("camera_id", Value::from("cam-0"))]);
    assert!(matches!(
        decode_designate_track(&args),
        Err(VisionArgsError::Missing("bbox"))
    ));
    let boxless = Detection {
        bbox: None,
        class_label: "person".into(),
        confidence: 0.9,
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
    };
    assert!(matches!(
        designate_track_args("cam-0", &boxless),
        Err(VisionArgsError::Missing("bbox"))
    ));
}

#[test]
fn designate_refuses_non_finite_and_empty_boxes_and_clamps_confidence() {
    let with = |x: f64, w: f64, conf: f64| {
        map(vec![
            ("camera_id", Value::from("cam-0")),
            (
                "bbox",
                map(vec![
                    ("x", Value::from(x)),
                    ("y", Value::from(1.0)),
                    ("width", Value::from(w)),
                    ("height", Value::from(5.0)),
                ]),
            ),
            ("confidence", Value::from(conf)),
        ])
    };
    for bad in [
        with(f64::NAN, 5.0, 0.5),
        with(f64::INFINITY, 5.0, 0.5),
        with(-1.0, 5.0, 0.5),
        with(1.0, 0.0, 0.5),
        with(1.0, -3.0, 0.5),
    ] {
        assert!(matches!(
            decode_designate_track(&bad),
            Err(VisionArgsError::Decode { field: "bbox", .. })
        ));
    }
    let d = decode_designate_track(&with(1.0, 5.0, 7.0)).unwrap();
    assert_eq!(d.target.confidence, 1.0);
    let d = decode_designate_track(&with(1.0, 5.0, -2.0)).unwrap();
    assert_eq!(d.target.confidence, 0.0);
}

#[test]
fn the_stamped_owner_replaces_whatever_the_plugin_sent() {
    let spoofed = map(vec![
        ("model_id", Value::from("det")),
        (OWNER_FIELD, Value::from("com.example.victim")),
    ]);
    let stamped = with_owner(&spoofed, "com.example.caller");
    assert_eq!(owner_of(&stamped).unwrap(), "com.example.caller");
    let Value::Map(entries) = &stamped else {
        panic!("not a map");
    };
    assert_eq!(
        entries
            .iter()
            .filter(|(k, _)| k.as_str() == Some(OWNER_FIELD))
            .count(),
        1
    );
    assert_eq!(field(&stamped, "model_id").unwrap().as_str(), Some("det"));
    assert!(owner_of(&map(vec![(OWNER_FIELD, Value::from(""))])).is_err());
}

#[test]
fn a_continued_designation_carries_the_hosts_word_on_the_lease() {
    let mut target = Detection {
        bbox: Some(BoundingBox {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
        }),
        class_label: "person".into(),
        confidence: 0.9,
        track_id: Some(7),
        assoc_confidence: None,
        lock_state: None,
        attributes: None,
        mask: None,
        keypoints: None,
        depth: None,
        world_pos: None,
        track_state: None,
        appearance_id: None,
    };
    let plain = decode_designate_track(&designate_track_args("cam", &target).unwrap()).unwrap();
    assert!(!plain.continues && !plain.motion_lease);
    assert_eq!(plain.track_id, None);

    let args = continue_track_args("cam", &target).unwrap();
    assert!(decode_designate_track(&args).unwrap().continues);
    // A plugin claiming the lease itself is overruled by the host.
    let spoofed = stamped(&args, MOTION_LEASE_FIELD, Value::Boolean(true));
    let sent = with_designator(&spoofed, "com.example.follow", false);
    let d = decode_designate_track(&sent).unwrap();
    assert!(d.continues && !d.motion_lease);
    assert_eq!(owner_of(&sent).unwrap(), "com.example.follow");
    let sent = with_designator(&args, "com.example.follow", true);
    assert!(decode_designate_track(&sent).unwrap().motion_lease);

    let picked = stamped(&args, "track_id", Value::from(12));
    assert_eq!(decode_designate_track(&picked).unwrap().track_id, Some(12));
    for bad in [Value::Nil, Value::from("12"), Value::from(1.5)] {
        let args = stamped(&args, "track_id", bad);
        assert_eq!(decode_designate_track(&args).unwrap().track_id, None);
    }
    target.bbox = None;
    assert!(continue_track_args("cam", &target).is_err());
}

#[test]
fn request_detection_round_trips_and_bounds_the_hold() {
    let args = with_owner(
        &request_detection_args("belly", 6_000),
        "com.example.follow",
    );
    assert_eq!(
        decode_request_detection(&args).unwrap(),
        RequestDetection {
            kind: DemandKind::Detection,
            camera_id: "belly".into(),
            hold_ms: 6_000,
            owner: "com.example.follow".into(),
        }
    );
    // Zero releases; the maximum is accepted; past it is refused.
    let at = |hold: Value| {
        map(vec![
            ("camera_id", Value::from("belly")),
            ("hold_ms", hold),
            (OWNER_FIELD, Value::from("operator")),
        ])
    };
    assert_eq!(
        decode_request_detection(&at(Value::from(0)))
            .unwrap()
            .hold_ms,
        0
    );
    assert_eq!(
        decode_request_detection(&at(Value::from(MAX_DETECTION_HOLD_MS)))
            .unwrap()
            .hold_ms,
        MAX_DETECTION_HOLD_MS
    );
    assert_eq!(
        decode_request_detection(&at(Value::from(2000.0)))
            .unwrap()
            .hold_ms,
        2000
    );
    for bad in [
        Value::from(MAX_DETECTION_HOLD_MS + 1),
        Value::from(-1),
        Value::from(1.5),
        Value::from("6000"),
    ] {
        assert!(matches!(
            decode_request_detection(&at(bad)),
            Err(VisionArgsError::Decode {
                field: "hold_ms",
                ..
            })
        ));
    }
    // Without an owner there is no lease to key.
    assert!(decode_request_detection(&request_detection_args("belly", 1)).is_err());
    assert!(decode_request_detection(&with_owner(&request_detection_args("", 1), "o")).is_err());
}

#[test]
fn a_depth_or_surfaces_lease_carries_its_kind_and_a_bad_kind_is_refused() {
    // A detection lease carries no kind, so an older engine reads it.
    let Value::Map(entries) = request_detection_args("main", 1) else {
        panic!("not a map");
    };
    assert!(entries.iter().all(|(k, _)| k.as_str() != Some("kind")));
    for kind in DemandKind::ALL {
        let args = with_owner(&request_demand_args(kind, "main", 6_000), "operator");
        assert_eq!(decode_request_detection(&args).unwrap().kind, kind);
        assert_eq!(DemandKind::parse(kind.as_str()), Some(kind));
    }
    let bad = map(vec![
        ("camera_id", Value::from("main")),
        ("hold_ms", Value::from(1)),
        ("kind", Value::from("segmentation")),
        (OWNER_FIELD, Value::from("operator")),
    ]);
    assert!(matches!(
        decode_request_detection(&bad),
        Err(VisionArgsError::Decode { field: "kind", .. })
    ));
}

#[test]
fn the_request_detection_reply_round_trips() {
    for (kind, until_ms) in [
        (DemandKind::Detection, Some(12_345)),
        (DemandKind::Depth, None),
        (DemandKind::Surfaces, Some(7)),
    ] {
        let reply = DetectionDemandReply {
            kind,
            camera_id: "main".into(),
            detecting: until_ms.is_some(),
            until_ms,
        };
        assert_eq!(
            decode_request_detection_reply(&request_detection_reply(&reply)).unwrap(),
            reply
        );
    }
    // An engine that predates `kind` replies without it: a detection reply.
    let old = map(vec![
        ("camera_id", Value::from("main")),
        ("detecting", Value::Boolean(false)),
        ("until_ms", Value::Nil),
    ]);
    assert_eq!(
        decode_request_detection_reply(&old).unwrap().kind,
        DemandKind::Detection
    );
}
