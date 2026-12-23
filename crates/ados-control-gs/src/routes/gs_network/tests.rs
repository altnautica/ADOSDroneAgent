use super::*;

/// The exact aggregate-view shape the `/network` route returns on a
/// fresh ground station with no config, no command socket, and no store: the
/// manager-absent defaults for every leg. The AP leg's running flag is the
/// live probe, so the fixture composes the static legs over an explicit
/// not-running AP rather than calling the `systemctl`/`iw` probe.
#[test]
fn network_aggregate_default_shape_is_the_golden_fixture() {
    let cfg = json!({});
    // The AP leg as composed when the live probe reports the unit down: the
    // resolved SSID + default channel + default interface, with the gateway +
    // clients gated off.
    let ap = ap_view_compose(
        "ADOS-GS-0000",
        DEFAULT_AP_CHANNEL,
        AP_IFACE,
        false,
        Some(false),
        Vec::new(),
    );
    let priority = priority_list_from(None);
    let share = share_uplink_flag(&cfg);

    // Compose the body the way the handler does, for the legs that do not need
    // async seams (wifi_client / modem / active_uplink degrade independently;
    // tested separately).
    let body = json!({
        "ap": ap,
        "priority": priority,
        "share_uplink": share,
    });
    let want = json!({
        "ap": {
            "enabled": false,
            "running": false,
            // An empty config has no device id, so the SSID resolves to the
            // zero-padded short id, matching the live hostapd manager over a
            // fresh box (NOT the raw `ADOS-{device_id}` template).
            "ssid": "ADOS-GS-0000",
            // The channel is the manager's default (6), never null.
            "channel": 6,
            // The interface is the manager's default AP interface, never null.
            "interface": "wlan0",
            // The gateway + clients are gated off while the AP is down.
            "gateway": null,
            "connected_clients": [],
        },
        "priority": ["eth0", "wlan0_client", "wwan0", "usb0"],
        "share_uplink": false,
    });
    assert_eq!(body, want);
}

#[test]
fn ap_view_compose_running_shape_carries_gateway_and_clients() {
    // The live shape the bench observed: a running AP reports enabled +
    // running true, the resolved SSID, channel, interface, the 192.168.4.1
    // gateway, and the associated station MAC.
    let view = json!(ap_view_compose(
        "ADOS-GS-D9DB",
        6,
        "wlan0",
        true,
        Some(true),
        vec!["dc:ea:e7:30:74:a6".to_string()],
    ));
    let want = json!({
        "enabled": true,
        "running": true,
        "ssid": "ADOS-GS-D9DB",
        "channel": 6,
        "interface": "wlan0",
        "gateway": "192.168.4.1",
        "connected_clients": ["dc:ea:e7:30:74:a6"],
    });
    assert_eq!(view, want);
}

/// The switch is the saved setting and `running` is what the radio does: an AP
/// that is switched on and did not start reads on and not running, and an
/// unanswered probe leaves only the running state unknown.
#[test]
fn the_switch_and_the_running_state_are_reported_apart() {
    for running in [Some(false), None] {
        let view = json!(ap_view_compose(
            "ADOS-GS-ABCD",
            11,
            "wlan0",
            true,
            running,
            Vec::new()
        ));
        assert_eq!(view["enabled"], json!(true));
        assert_eq!(view["running"], json!(running));
        assert_eq!(view["ssid"], json!("ADOS-GS-ABCD"));
        assert_eq!(view["channel"], json!(11));
        assert_eq!(view["gateway"], Value::Null);
        assert_eq!(view["connected_clients"], json!([]));
    }
}

#[test]
fn ap_interface_reads_the_configured_value_and_falls_back_when_it_is_blank() {
    // These assertions pin the CONFIG parsing only. On a host with no
    // /sys/class/net to enumerate -- every developer machine, and this test
    // runner -- resolution finds no candidate and the fallback answers, so
    // a passing run here says nothing about driver classification. The
    // resolver's own behaviour is pinned where it lives, in
    // ados_protocol::netif, against a fixture sysfs tree.
    assert_eq!(ap_interface(&json!({})), "wlan0");
    assert_eq!(
        ap_interface(&json!({"network": {"hotspot": {"interface": "  "}}})),
        "wlan0"
    );
    // A configured interface this box does not have cannot be classified,
    // so it is reported as asked for rather than silently replaced.
    assert_eq!(
        ap_interface(&json!({"network": {"hotspot": {"interface": "ap0"}}})),
        "ap0"
    );
}

#[test]
fn parse_station_dump_extracts_lowercased_macs() {
    // The `iw … station dump` output: each station starts with a
    // `Station <mac> (on <iface>)` line; the MAC is the second token,
    // lowercased. Indented detail lines (tx bytes, signal, etc.) are ignored.
    let dump = "Station DC:EA:E7:30:74:A6 (on wlan0)\n\
                    \tinactive time:\t40 ms\n\
                    \trx bytes:\t12345\n\
                    \tsignal:  \t-42 dBm\n\
                    Station aa:bb:cc:dd:ee:ff (on wlan0)\n\
                    \ttx bytes:\t67890\n";
    assert_eq!(
        parse_station_dump(dump),
        vec![
            "dc:ea:e7:30:74:a6".to_string(),
            "aa:bb:cc:dd:ee:ff".to_string(),
        ]
    );
    // No stations → the empty list.
    assert_eq!(parse_station_dump(""), Vec::<String>::new());
    assert_eq!(
        parse_station_dump("Some unrelated output\n"),
        Vec::<String>::new()
    );
}

/// The configured legs are real with the daemon down; every measured leg is an
/// explicit `null`, never a default that reads as a measurement.
#[test]
fn modem_body_reports_config_legs_and_nulls_every_unreported_leg() {
    let cfg: Map<String, Value> =
        serde_json::from_value(json!({"enabled": true, "apn": "internet", "cap_gb": 2.0})).unwrap();
    let v = json!(modem_body(&cfg, &ModemReport::default()));
    // Configured: real.
    assert_eq!(v["enabled"], json!(true));
    assert_eq!(v["apn"], json!("internet"));
    assert_eq!(v["cap_mb"], json!(2048)); // 2 GB → 2048 MB
    for leg in [
        "connected",
        "iface",
        "ip",
        "signal_quality",
        "technology",
        "operator",
        "state",
        "data_used_mb",
        "percent",
    ] {
        assert_eq!(v[leg], Value::Null, "{leg} must be null, not a default");
        assert!(
            v.as_object().unwrap().contains_key(leg),
            "{leg} must be present as an explicit null"
        );
    }
    // An empty modem config: nothing is configured, so nothing is claimed.
    let v2 = json!(modem_body(&Map::new(), &ModemReport::default()));
    assert_eq!(v2["apn"], Value::Null);
    assert_eq!(v2["enabled"], json!(false));
    assert_eq!(
        v2["cap_mb"],
        Value::Null,
        "no configured cap is not a 0 MB cap"
    );
}

/// The view over the net daemon's own reply line, read off a socket: the live
/// legs, the usage, and the just-written cap over the tracker's stale one.
#[cfg(unix)]
#[tokio::test]
async fn modem_view_carries_the_daemons_live_report() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let live = LiveModem {
        mode: ados_net::managers::ModemMode::Dbus,
        present: Some(true),
        connected: Some(true),
        iface: Some("wwan0".into()),
        ip: Some("10.64.12.7".into()),
        state: Some("connected".into()),
        signal_quality: Some(71),
        technology: Some("lte".into()),
        operator: Some("Example Mobile".into()),
    };
    let reply = json!({
        "ok": true,
        "modem": live,
        "usage": {"data_used_mb": 512, "cap_mb": 5120, "percent": 10.0, "state": "ok"},
    });
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("wifi-cmd.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    let server = tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 64];
        let n = conn.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"{\"op\":\"modem_status\"}\n");
        conn.write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    });
    let report = modem_report(&sock).await;
    server.await.unwrap();

    let cfg: Map<String, Value> =
        serde_json::from_value(json!({"enabled": true, "cap_gb": 1.0})).unwrap();
    let v = json!(modem_body(&cfg, &report));
    assert_eq!(v["connected"], json!(true));
    assert_eq!(v["iface"], json!("wwan0"));
    assert_eq!(v["ip"], json!("10.64.12.7"));
    assert_eq!(v["state"], json!("connected"));
    assert_eq!(v["signal_quality"], json!(71));
    assert_eq!(v["technology"], json!("lte"));
    assert_eq!(v["operator"], json!("Example Mobile"));
    assert_eq!(v["data_used_mb"], json!(512));
    assert_eq!(v["cap_mb"], json!(1024));
    assert_eq!(v["percent"], json!(50.0));

    // With no cap configured the view shows the one the daemon enforces.
    let v = json!(modem_body(&Map::new(), &report));
    assert_eq!(v["cap_mb"], json!(5120));
    assert_eq!(v["percent"], json!(10.0));
    // A cleared cap has nothing to be a percentage of.
    let cleared: Map<String, Value> = serde_json::from_value(json!({"cap_gb": 0})).unwrap();
    assert_eq!(json!(modem_body(&cleared, &report))["percent"], Value::Null);
}

#[test]
fn wifi_client_view_is_unknown_when_the_daemon_does_not_answer() {
    // The daemon is down: the station state is unknown, while the
    // enabled_on_boot config fact is still reported.
    let v = json!(wifi_client_view_compose(None, true));
    let want = json!({
        "enabled_on_boot": true,
        "connected": null,
        "ssid": null,
        "signal": null,
        "ip": null,
    });
    assert_eq!(v, want);
}

#[test]
fn wifi_client_view_reshapes_a_status_reply() {
    // A wifi_status reply carries the full station status; the view picks the
    // four live legs + the enabled_on_boot flag from the client config.
    let status: Map<String, Value> = serde_json::from_value(json!({
        "ok": true,
        "connected": true,
        "ssid": "HomeNet",
        "bssid": "aa:bb:cc:dd:ee:ff",
        "signal": 72,
        "ip": "192.168.1.50",
        "gateway": "192.168.1.1",
        "security": "WPA2",
    }))
    .unwrap();
    let v = json!(wifi_client_view_compose(Some(&status), true));
    let want = json!({
        "enabled_on_boot": true,
        "connected": true,
        "ssid": "HomeNet",
        "signal": 72,
        "ip": "192.168.1.50",
    });
    assert_eq!(v, want);
}

#[test]
fn priority_list_falls_back_to_the_default_chain() {
    // Absent file → the default chain.
    assert_eq!(
        priority_list_from(None),
        json!(["eth0", "wlan0_client", "wwan0", "usb0"])
    );
    // An empty list → the default chain.
    let empty: Map<String, Value> = serde_json::from_value(json!({"priority": []})).unwrap();
    assert_eq!(
        priority_list_from(Some(&empty)),
        json!(["eth0", "wlan0_client", "wwan0", "usb0"])
    );
    // A non-string member → the default chain.
    let bad: Map<String, Value> = serde_json::from_value(json!({"priority": ["eth0", 7]})).unwrap();
    assert_eq!(
        priority_list_from(Some(&bad)),
        json!(["eth0", "wlan0_client", "wwan0", "usb0"])
    );
}

#[test]
fn priority_list_honours_a_valid_custom_list() {
    let custom: Map<String, Value> =
        serde_json::from_value(json!({"priority": ["wlan0_client", "eth0"]})).unwrap();
    assert_eq!(
        priority_list_from(Some(&custom)),
        json!(["wlan0_client", "eth0"])
    );
}

#[test]
fn share_uplink_flag_reads_the_config_and_defaults_false() {
    assert!(!share_uplink_flag(&json!({})));
    assert!(!share_uplink_flag(&json!({"ground_station": {}})));
    assert!(share_uplink_flag(
        &json!({"ground_station": {"share_uplink": true}})
    ));
    assert!(!share_uplink_flag(
        &json!({"ground_station": {"share_uplink": false}})
    ));
}

/// With no wired port nothing is claimed: the cable state stays unknown
/// rather than reading as unplugged. A live port's legs are the readings.
#[test]
fn ethernet_body_reports_the_live_port_and_claims_nothing_without_one() {
    let none = json!(ethernet_body(None, None));
    assert_eq!(none["connection_name"], Value::Null);
    assert_eq!(none["link"], Value::Null);
    assert_eq!(none["current_ip"], Value::Null);

    let port = WiredLink {
        iface: "end1".into(),
        link: Some(true),
        speed_mbps: Some(1000),
        ip: Some("192.168.1.50".into()),
        gateway: Some("192.168.1.1".into()),
    };
    let body = json!(ethernet_body(Some("netplan-end1".into()), Some(&port)));
    assert_eq!(body["link"], json!(true));
    assert_eq!(body["speed_mbps"], json!(1000));
    assert_eq!(body["current_ip"], json!("192.168.1.50"));
    assert_eq!(body["current_gateway"], json!("192.168.1.1"));
    assert_eq!(body["mode"], Value::Null, "the saved profile is not read");
}

#[test]
fn ip_output_parses_to_address_and_gateway() {
    assert_eq!(
        parse_inet_addr(
            "2: end1    inet 192.168.1.50/24 brd 192.168.1.255 scope global dynamic end1\n"
        )
        .as_deref(),
        Some("192.168.1.50")
    );
    assert_eq!(parse_inet_addr(""), None);
    assert_eq!(
        parse_default_via("default via 192.168.1.1 proto dhcp src 192.168.1.50 metric 100\n")
            .as_deref(),
        Some("192.168.1.1")
    );
    assert_eq!(parse_default_via(""), None);
}

#[test]
fn pick_primary_connection_prefers_the_active_ethernet_on_the_interface() {
    // The bench shape: an active netplan-eth0 802-3-ethernet on eth0 is the
    // primary, so connection_name reads "netplan-eth0" (NOT null).
    let saved = vec![
        vec![
            "netplan-eth0".into(),
            "802-3-ethernet".into(),
            "eth0".into(),
        ],
        vec![
            "preconfigured".into(),
            "802-11-wireless".into(),
            "wlan0".into(),
        ],
    ];
    let active = vec![vec![
        "netplan-eth0".into(),
        "802-3-ethernet".into(),
        "eth0".into(),
    ]];
    assert_eq!(
        pick_primary_connection_name(&saved, &active, "eth0"),
        Some("netplan-eth0".to_string())
    );
}

#[test]
fn pick_primary_connection_falls_back_to_a_saved_profile_on_the_interface() {
    // No active ethernet, but a saved profile pinned to eth0 → that name.
    let saved = vec![vec![
        "Wired connection 1".into(),
        "802-3-ethernet".into(),
        "eth0".into(),
    ]];
    let active: Vec<Vec<String>> = vec![];
    assert_eq!(
        pick_primary_connection_name(&saved, &active, "eth0"),
        Some("Wired connection 1".to_string())
    );
}

#[test]
fn pick_primary_connection_falls_back_to_the_first_ethernet_of_any_device() {
    // No match on the interface; the first saved ethernet of any device wins.
    let saved = vec![vec![
        "Office".into(),
        "802-3-ethernet".into(),
        "enp3s0".into(),
    ]];
    let active: Vec<Vec<String>> = vec![];
    assert_eq!(
        pick_primary_connection_name(&saved, &active, "eth0"),
        Some("Office".to_string())
    );
}

#[test]
fn pick_primary_connection_returns_none_without_an_ethernet_profile() {
    // Only wireless connections → null, the non-NM-ethernet default.
    let saved = vec![vec![
        "HomeWiFi".into(),
        "802-11-wireless".into(),
        "wlan0".into(),
    ]];
    let active: Vec<Vec<String>> = vec![];
    assert_eq!(pick_primary_connection_name(&saved, &active, "eth0"), None);
    // An empty NM list (no nmcli / no connections) is also null.
    assert_eq!(pick_primary_connection_name(&[], &[], "eth0"), None);
}

#[test]
fn parse_nmcli_terse_handles_escapes_and_short_rows() {
    // Plain colon split, truncated to the requested column count.
    assert_eq!(
        parse_nmcli_terse("netplan-eth0:802-3-ethernet:eth0\n", 3),
        vec![vec![
            "netplan-eth0".to_string(),
            "802-3-ethernet".to_string(),
            "eth0".to_string()
        ]]
    );
    // A name with an escaped colon stays one field.
    assert_eq!(
        parse_nmcli_terse_line(r"My\:Conn:802-3-ethernet:eth0"),
        vec!["My:Conn", "802-3-ethernet", "eth0"]
    );
    // Blank lines are skipped and rows shorter than the field count dropped.
    assert_eq!(
        parse_nmcli_terse("a:b:c\n\nx:y\n", 3),
        vec![vec!["a".to_string(), "b".to_string(), "c".to_string()]]
    );
    // A missing trailing device column is preserved as an empty field.
    assert_eq!(
        parse_nmcli_terse_line("name:802-3-ethernet:"),
        vec!["name", "802-3-ethernet", ""]
    );
}

#[test]
fn modem_status_never_claims_no_modem_without_looking() {
    // The daemon looked: its answer stands.
    let seen = modem_status_body(Some(true), true);
    assert_eq!((seen.present, seen.reason), (Some(true), "detected"));
    let none = modem_status_body(Some(false), true);
    assert_eq!((none.present, none.reason), (Some(false), "no_modem"));
    // Nothing looked: a working modem must not read as "No modem detected".
    let unknown = modem_status_body(None, true);
    assert_eq!((unknown.present, unknown.reason), (None, "not_probed"));
    // Without ModemManager there is nothing to probe with, and that is a fact.
    let no_manager = modem_status_body(None, false);
    assert_eq!(
        (no_manager.present, no_manager.reason),
        (Some(false), "modemmanager_not_installed")
    );
}

#[test]
fn json_truthy_matches_python_bool() {
    assert!(!json_truthy(&Value::Null));
    assert!(!json_truthy(&json!(false)));
    assert!(json_truthy(&json!(true)));
    assert!(!json_truthy(&json!(0)));
    assert!(json_truthy(&json!(1)));
    assert!(!json_truthy(&json!("")));
    assert!(json_truthy(&json!("x")));
}

// --- Pure test seams mirroring the async handlers' composition, so the
// shapes can be asserted without the socket / store wiring. ---

/// The priority list as composed from an optional priority-file object.
fn priority_list_from(obj: Option<&Map<String, Value>>) -> Value {
    let default = || Value::Array(DEFAULT_PRIORITY.iter().map(|s| json!(s)).collect());
    let Some(obj) = obj else { return default() };
    let Some(arr) = obj.get("priority").and_then(Value::as_array) else {
        return default();
    };
    if arr.is_empty() || !arr.iter().all(Value::is_string) {
        return default();
    }
    Value::Array(arr.clone())
}

/// The router's live sentinel names the active uplink even with the store off,
/// so a live Ethernet lane no longer reads as no uplink.
#[test]
fn active_uplink_reads_the_router_sentinel_before_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let flag = dir.path().join("uplink-active");
    assert_eq!(active_uplink_from(&flag, None), Value::Null);
    assert_eq!(
        active_uplink_from(&flag, Some(json!("wlan0_client"))),
        json!("wlan0_client")
    );
    std::fs::write(
        &flag,
        r#"{"active_uplink":"eth0","internet_reachable":true}"#,
    )
    .unwrap();
    assert_eq!(active_uplink_from(&flag, None), json!("eth0"));
    assert_eq!(active_uplink_from(&flag, Some(Value::Null)), json!("eth0"));
}

#[test]
fn a_malformed_config_nulls_the_config_derived_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, "network: [unterminated\n").unwrap();
    let err = load_network_config(&path).unwrap_err();
    let mut typed = GroundStationNetwork {
        active_uplink: Value::Null,
        ap: ap_view_compose(
            "ADOS-GS-0000",
            DEFAULT_AP_CHANNEL,
            AP_IFACE,
            false,
            Some(true),
            vec![],
        ),
        config_error: None,
        ethernet: None,
        modem_4g: modem_body(&Map::new(), &ModemReport::default()),
        priority: vec!["eth0".into()],
        share_uplink: Some(false),
        wifi_client: wifi_client_view_compose(None, false),
    };
    mark_config_error(&mut typed, err.clone());
    let body = json!(typed);
    assert_eq!(body["configError"], json!(err));
    assert_eq!(body["ap"]["channel"], Value::Null);
    assert_eq!(body["ap"]["ssid"], Value::Null);
    assert_eq!(
        body["ap"]["running"],
        json!(true),
        "live legs stay as probed"
    );
    assert!(body.get("share_uplink").is_none());
    assert_eq!(body["priority"], json!(["eth0"]));
}

#[test]
fn a_wrong_typed_hotspot_channel_is_a_config_error_not_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.yaml");
    // Valid YAML, wrong type: the raw read alone would report channel 6.
    std::fs::write(&path, "network:\n  hotspot:\n    channel: eleven\n").unwrap();
    let err = load_network_config(&path).unwrap_err();
    assert!(err.contains("channel"), "error names the field: {err}");

    std::fs::write(&path, "network:\n  hotspot:\n    channel: 11\n").unwrap();
    let cfg = load_network_config(&path).unwrap();
    assert_eq!(cfg["network"]["hotspot"]["channel"], json!(11));
}

#[test]
fn hotspot_slice_conforms_to_the_schema() {
    ados_config::schema::assert_slice_conforms::<HotspotSection>(HOTSPOT_POINTER);
}
