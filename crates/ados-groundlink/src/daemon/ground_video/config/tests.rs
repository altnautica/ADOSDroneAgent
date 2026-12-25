use super::*;
use ados_protocol::mediamtx_api::ApiKey;
use serde_norway::Value;

fn unpaired() -> Credentials {
    Credentials {
        api: ApiKey::new("test-key"),
        rtsp_read: None,
    }
}

#[test]
fn the_ground_path_waits_for_a_publisher_that_only_this_box_may_be() {
    let yaml = render(&["192.168.1.50".to_string()], false, &unpaired());
    let doc: Value = serde_norway::from_str(&yaml).unwrap();
    assert_eq!(
        doc["paths"],
        serde_norway::from_str::<Value>("main:\n  source: publisher\n").unwrap()
    );
    // The ingest publishes over RTSP on TCP, from loopback, with no credential.
    assert_eq!(
        doc["rtspTransports"],
        serde_norway::from_str::<Value>("[tcp]").unwrap()
    );
    let users = doc["authInternalUsers"].as_sequence().unwrap();
    let publishers: Vec<&Value> = users
        .iter()
        .filter(|u| {
            u["permissions"]
                .as_sequence()
                .unwrap()
                .iter()
                .any(|p| p["action"].as_str() == Some("publish"))
        })
        .collect();
    assert_eq!(publishers.len(), 1);
    assert_eq!(publishers[0]["user"].as_str(), Some("any"));
    assert_eq!(publishers[0]["pass"].as_str(), Some(""));
    assert_eq!(
        publishers[0]["ips"],
        serde_norway::from_str::<Value>("['127.0.0.1', '::1']").unwrap()
    );
    // Ground-profile values from the shared generator.
    assert_eq!(doc["hlsVariant"], Value::String("mpegts".into()));
    assert_eq!(doc["webrtcAddress"], Value::String("127.0.0.1:8889".into()));
    assert_eq!(
        doc["webrtcAdditionalHosts"][0],
        Value::String("192.168.1.50".into())
    );
    assert!(!yaml.contains("sourceOnDemand"));
    assert_eq!(
        doc["authInternalUsers"][0]["pass"],
        Value::String("test-key".into())
    );
}

/// A ground station on somebody's own computer with sharing off opens nothing on
/// their network: the publish leg, the ICE socket and the advertised candidates
/// are all loopback, and no interface is scanned for candidates.
#[test]
fn a_loopback_ground_config_binds_and_advertises_only_loopback() {
    let yaml = render(&["192.168.1.50".to_string()], true, &unpaired());
    let doc: Value = serde_norway::from_str(&yaml).unwrap();
    assert_eq!(doc["rtspAddress"], Value::String("127.0.0.1:8554".into()));
    assert_eq!(doc["webrtcAddress"], Value::String("127.0.0.1:8889".into()));
    assert_eq!(
        doc["webrtcLocalUDPAddress"],
        Value::String("127.0.0.1:8189".into())
    );
    assert_eq!(doc["webrtcIPsFromInterfaces"], Value::Bool(false));
    assert_eq!(
        doc["webrtcAdditionalHosts"],
        serde_norway::from_str::<Value>("[127.0.0.1]").unwrap()
    );
    // The pass-through LAN IP is not advertised, whatever was detected.
    assert!(!yaml.contains("192.168.1.50"));
    assert_eq!(
        doc["paths"]["main"]["source"],
        Value::String("publisher".into())
    );
}
