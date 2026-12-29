//! Who may read over RTSP from another machine, and how a running media server
//! follows the node's pairing.

use super::*;
use crate::mediamtx::access::lan_readers;
use ados_protocol::rtsp_read::RtspReadKey;
use std::net::IpAddr;

/// Whether the rendered permission table lets `ip` read with `login`, matched
/// the way mediamtx matches it: the first entry whose addresses, action and
/// credentials all fit.
fn may_read(config: &Value, ip: &str, login: Option<(&str, &str)>) -> bool {
    let ip: IpAddr = ip.parse().unwrap();
    config["authInternalUsers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| {
            let ips = u["ips"].as_array().unwrap();
            let from_here = ips.is_empty()
                || ips
                    .iter()
                    .any(|i| i.as_str().unwrap().parse::<IpAddr>().unwrap() == ip);
            let reads = u["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["action"] == "read");
            let known = u["user"] == "any"
                || login.is_some_and(|(user, pass)| u["user"] == user && u["pass"] == pass);
            from_here && reads && known
        })
}

#[cfg(unix)]
fn read_config(mgr: &MediamtxManager) -> Value {
    serde_norway::from_str(&std::fs::read_to_string(mgr.config_path()).unwrap()).unwrap()
}

#[test]
fn a_lan_read_needs_the_secret_and_an_unpaired_node_has_none() {
    let streams = vec![("main".to_string(), "publisher".to_string())];
    let key = RtspReadKey::derive("pairing-key");
    let paired = Credentials {
        api: KEY.api.clone(),
        rtsp_read: Some(key.clone()),
    };
    let viewer = Some(("viewer", key.secret()));
    for profile in [MediamtxProfile::Air, MediamtxProfile::Ground] {
        let render = |credentials: &Credentials| -> Value {
            let params = ConfigParams::new(profile, credentials, &[], &streams);
            serde_norway::from_str(&mediamtx_config_yaml(&params)).unwrap()
        };

        let config = render(&paired);
        assert!(may_read(&config, "192.168.1.50", viewer), "{profile:?}");
        assert!(!may_read(&config, "192.168.1.50", None));
        assert!(!may_read(
            &config,
            "192.168.1.50",
            Some(("viewer", "pairing-key"))
        ));
        assert!(may_read(&config, "127.0.0.1", None), "on-box stays free");

        let config = render(&KEY);
        assert!(!may_read(&config, "192.168.1.50", None), "{profile:?}");
        assert!(!may_read(&config, "192.168.1.50", viewer));
        assert!(may_read(&config, "::1", None));
    }
}

#[test]
fn only_sessions_reading_from_another_machine_are_closed() {
    let sessions = serde_json::json!({ "items": [
        { "id": "encoder", "remoteAddr": "127.0.0.1:40000", "state": "publish" },
        { "id": "tap", "remoteAddr": "127.0.0.1:40001", "state": "read" },
        { "id": "tap6", "remoteAddr": "[::1]:40002", "state": "read" },
        { "id": "node", "remoteAddr": "192.168.1.60:40003", "state": "read" },
        { "id": "node6", "remoteAddr": "[fe80::1]:40004", "state": "read" },
    ]});
    assert_eq!(lan_readers(&sessions), ["node", "node6"]);
    assert!(lan_readers(&serde_json::json!({})).is_empty());
}

/// Pairing and unpairing a node with its media server up changes the table in
/// place and nothing else, so no session on the node is dropped.
#[cfg(unix)]
#[tokio::test]
async fn a_running_server_follows_the_pairing() {
    let dir = tempfile::tempdir().unwrap();
    let pairing = dir.path().join("pairing.json");
    let mut mgr = MediamtxManager::new(dir.path()).with_ports(1, 1, 0, 0);
    mgr.set_pairing_json(pairing.clone());
    let streams = vec![("main".to_string(), "publisher".to_string())];
    mgr.write_config_with_ips(&streams, &["192.168.1.50".to_string()])
        .await
        .unwrap();
    let sleep = vec!["30".to_string()];
    mgr.adopt_process(crate::process::ManagedProcess::spawn("mediamtx", "sleep", &sleep).unwrap());
    let unpaired = read_config(&mgr);

    std::fs::write(&pairing, r#"{"paired":true,"api_key":"k"}"#).unwrap();
    mgr.follow_pairing().await;
    let paired = read_config(&mgr);
    let key = RtspReadKey::derive("k");
    assert!(may_read(
        &paired,
        "192.168.1.60",
        Some(("viewer", key.secret()))
    ));
    assert!(!may_read(&paired, "192.168.1.60", None));
    let without_users = |config: &Value| {
        let mut config = config.as_object().unwrap().clone();
        config.remove("authInternalUsers");
        config
    };
    assert_eq!(without_users(&paired), without_users(&unpaired));

    std::fs::write(&pairing, "{}").unwrap();
    mgr.follow_pairing().await;
    assert_eq!(read_config(&mgr), unpaired);

    mgr.stop().await;
}
