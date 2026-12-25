use super::*;

fn ops_are_unique<T: CommandSet>() {
    let mut ops = T::OPS.to_vec();
    ops.sort_unstable();
    ops.dedup();
    assert_eq!(ops.len(), T::OPS.len());
}

/// Every declared operation parses, and nothing else does.
fn every_op_parses<T: CommandSet>() {
    ops_are_unique::<T>();
    for op in T::OPS {
        let line = json!({(T::TAG): op}).to_string();
        assert!(parse::<T>(line.as_bytes()).is_ok(), "{op}");
    }
    let line = json!({(T::TAG): "no_such_op"}).to_string();
    assert_eq!(
        parse::<T>(line.as_bytes()).err(),
        Some(CommandError::UnknownOp("no_such_op".into()))
    );
}

#[test]
fn every_socket_serves_its_operations_and_names_an_unknown_one() {
    every_op_parses::<AuxCommand>();
    every_op_parses::<WfbCommand>();
    every_op_parses::<RadioCommand>();
    every_op_parses::<GroundlinkCommand>();
    every_op_parses::<PairingCommand>();
    every_op_parses::<HidCommand>();
    every_op_parses::<PicCommand>();
    every_op_parses::<ButtonsCommand>();
    every_op_parses::<CrsfCommand>();
    every_op_parses::<TunnelCommand>();
    every_op_parses::<SupervisorCommand>();
    every_op_parses::<VideoSourceCommand>();
    every_op_parses::<EncoderCommand>();
    every_op_parses::<NetCommand>();
    every_op_parses::<GpioCommand>();
    every_op_parses::<GnssCommand>();
}

#[test]
fn a_request_that_names_no_operation_is_malformed() {
    for line in [&b"not json"[..], b"", b"[]", b"{}", br#"{"op":7}"#] {
        assert!(
            matches!(parse::<RadioCommand>(line), Err(CommandError::Malformed(_))),
            "{line:?}"
        );
    }
    // A known operation with a field of the wrong type is not an unknown one.
    let err = parse::<RadioCommand>(br#"{"op":"hop","channel":9000}"#).unwrap_err();
    assert!(err.to_string().starts_with("E_BAD_REQUEST: "), "{err}");
}

#[test]
fn a_null_or_missing_field_is_none_and_an_extra_one_is_ignored() {
    for line in [
        &br#"{"op":"hop"}"#[..],
        br#"{"op":"hop","channel":null}"#,
        br#"{"op":"hop","later_field":1}"#,
    ] {
        assert_eq!(parse(line), Ok(RadioCommand::Hop { channel: None }));
    }
    assert_eq!(
        parse(br#"{"op":"status","later_field":1}"#),
        Ok(RadioCommand::Status {})
    );
}

#[test]
fn a_command_survives_the_wire() {
    let cmd = CrsfCommand::SetChannels {
        channels: Some(vec![992; 16]),
        ttl_ms: Some(200),
        client_id: Some("op".into()),
        client_ticket: None,
        module: None,
    };
    let line = serde_json::to_vec(&cmd).unwrap();
    assert_eq!(parse(&line), Ok(cmd));
    let cmd = NetCommand::ModemConfig {
        apn: None,
        cap_gb: Some(2.0),
        enabled: Some(true),
    };
    let line = serde_json::to_vec(&cmd).unwrap();
    assert_eq!(parse(&line), Ok(cmd));
}

#[test]
fn a_pairing_command_carries_its_fields_under_args() {
    let cmd = PairingCommand::Approve {
        device_id: Some("relay-1".into()),
    };
    let wire = cmd.to_wire();
    assert_eq!(
        wire,
        json!({"op": "approve", "args": {"device_id": "relay-1"}})
    );
    let args = wire["args"].as_object().unwrap();
    assert_eq!(PairingCommand::from_args("approve", args), Ok(cmd));
    assert_eq!(
        PairingCommand::from_args("bogus", args),
        Err(CommandError::UnknownOp("bogus".into()))
    );
}
