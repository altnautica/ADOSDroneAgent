use super::*;

#[test]
fn not_implemented_carries_the_method_name() {
    let map = match not_implemented("mission.read") {
        Value::Map(m) => m,
        other => panic!("expected map, got {other:?}"),
    };
    let field = |key: &str| {
        map.iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .and_then(|(_, v)| v.as_str())
    };
    assert_eq!(field("error"), Some("not_implemented"));
    assert_eq!(field("method"), Some("mission.read"));
}

#[test]
fn host_error_renders_the_exact_wire_bodies() {
    // These strings are the contract SDK clients string-match on
    // (e.g. error.startswith("allowlist_violation:")). Lock them.
    assert_eq!(HostError::Rpc("boom".to_string()).body(), "boom");
    assert_eq!(
        HostError::CapabilityDenied("mavlink.write".to_string()).body(),
        "capability_denied: mavlink.write"
    );
    assert_eq!(
        HostError::AllowlistViolation("ffmpeg".to_string()).body(),
        "allowlist_violation: ffmpeg"
    );
}
