use super::*;

fn decode(v: serde_json::Value) -> Result<ClientFrame, PilotWireError> {
    decode_client(&rmp_serde::to_vec_named(&v).unwrap())
}

fn frame(op: &str, target_device: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"op": op, "src": "mc", "sid": "t1", "session": 3, "seq": 1, "t_ms": 5,
        "axes": [0.0, 0.0, 0.0, 0.0], "name": "pause", "target_device": target_device})
}

#[test]
fn every_surface_op_names_its_drone_by_device_id() {
    for op in SURFACE_OPS {
        let f = decode(frame(op, "drone-0001".into())).unwrap();
        assert_eq!(f.target_device.as_deref(), Some("drone-0001"), "{op}");
        assert_eq!(f.sid.as_deref(), Some("t1"), "{op}");
        let f = decode(frame(op, serde_json::Value::Null)).unwrap();
        assert_eq!(f.target_device, None, "{op}");
    }
}

#[test]
fn a_bad_target_is_malformed_never_absent() {
    let refused = |v| matches!(decode(v), Err(PilotWireError::Malformed { .. }));
    for op in SURFACE_OPS {
        for bad in [
            serde_json::json!(""),
            serde_json::json!(2),
            serde_json::json!("two words"),
            serde_json::json!("d".repeat(65)),
        ] {
            assert!(refused(frame(op, bad.clone())), "{op} {bad}");
        }
        // One that names a system id, as well or alone.
        let mut both = frame(op, "drone-0001".into());
        both["target"] = 1.into();
        assert!(refused(both), "{op}");
        let mut old = frame(op, serde_json::Value::Null);
        old["target"] = 1.into();
        assert!(refused(old), "{op}");
    }
}

#[test]
fn an_on_box_op_keeps_its_own_target_key() {
    let f = decode(serde_json::json!({"op": "setup.start", "target": "ground"})).unwrap();
    assert_eq!(f.target_device, None);
    assert!(matches!(f.request, Request::Other { .. }));
}
