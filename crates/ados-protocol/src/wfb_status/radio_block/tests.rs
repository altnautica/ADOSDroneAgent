use super::*;

/// The block over a status view holding exactly `body`'s keys.
fn block(body: Value) -> RadioBlock {
    build_radio_block(body.as_object())
}

/// The block as the wire object it serializes to.
fn wire(b: &RadioBlock) -> Map<String, Value> {
    match serde_json::to_value(b).unwrap() {
        Value::Object(map) => map,
        other => panic!("the block is an object, got {other}"),
    }
}

#[test]
fn the_frequency_and_band_follow_the_live_channel() {
    let on = |ch: i64| block(json!({"actual_channel": ch}));
    // 40 and 44 resolve like every other channel of the one table.
    assert_eq!(on(40).freq_mhz, Some(5200));
    assert_eq!(on(44).freq_mhz, Some(5220));
    assert_eq!(on(44).band.as_deref(), Some("u-nii-1"));
    assert_eq!(on(149).band.as_deref(), Some("u-nii-3"));
    // Channel 0 is no channel.
    let none = on(0);
    assert_eq!((none.channel, none.freq_mhz, none.band), (None, None, None));
}

#[test]
fn a_node_with_and_without_a_radio_answers_the_same_keys() {
    let absent = wire(&build_radio_block(None));
    let empty = wire(&block(json!({})));
    assert_eq!(
        absent.keys().collect::<Vec<_>>(),
        empty.keys().collect::<Vec<_>>()
    );
    assert_eq!(absent["state"], json!("absent"));
    assert_eq!(absent["paired"], json!(false));
    assert_eq!(absent["adapters"], json!([]));
    for (key, value) in &absent {
        if !["state", "paired", "adapters"].contains(&key.as_str()) {
            assert!(value.is_null(), "{key} reports {value} with no radio view");
        }
    }
}

#[test]
fn an_unknown_state_is_forwarded_as_written() {
    // A writer one version ahead: the reader must be able to show the word,
    // not a node without a radio.
    assert_eq!(block(json!({"state": "warp"})).state, "warp");
}

#[test]
fn a_verdict_nobody_reported_is_null_and_a_reported_one_rides_verbatim() {
    let junk = json!({"adapter_injection_ok": "yes", "adapter_usb_degraded": 1, "phy_muted": 0});
    for b in [block(json!({})), block(junk)] {
        assert_eq!(b.adapter_injection_ok, None);
        assert_eq!(b.adapter_usb_degraded, None);
        assert_eq!(b.phy_muted, None);
        assert_eq!(b.rf_unverified, None);
    }
    let b = block(json!({
        "adapter_injection_ok": false, "adapter_usb_degraded": true,
        "phy_muted": false, "rf_unverified": true,
    }));
    assert_eq!(b.adapter_injection_ok, Some(false));
    assert_eq!(b.adapter_usb_degraded, Some(true));
    assert_eq!(b.phy_muted, Some(false));
    assert_eq!(b.rf_unverified, Some(true));
}

#[test]
fn a_sentinel_or_zero_that_means_no_reading_is_null() {
    assert_eq!(block(json!({"rssi_dbm": RSSI_SENTINEL})).rssi_dbm, None);
    assert_eq!(block(json!({"rssi_dbm": -61.5})).rssi_dbm, Some(-61.5));
    assert_eq!(block(json!({"bitrate_kbps": 0})).bitrate_kbps, None);
    // A counted zero is a reading.
    assert_eq!(block(json!({"fec_failed": 0})).fec_lost, Some(0));
}

#[test]
fn the_regulatory_posture_reads_alike_from_either_end() {
    let pinned = block(json!({
        "reg_posture": {"mode": "region", "domain": "DE", "strict": true},
        "reg_domain": "DE",
        "reg_verified": true,
    }));
    assert_eq!(pinned.reg_posture, Some(RegPosture::new("DE", true)));
    assert_eq!(pinned.pinned_region.as_deref(), Some("DE"));
    assert_eq!(pinned.reg_verified, Some(true));

    let open = block(json!({
        "reg_posture": {"mode": "unrestricted", "domain": null, "strict": false},
    }));
    assert_eq!(open.reg_posture, Some(RegPosture::new("", false)));
    assert_eq!(open.pinned_region, None);
}

#[test]
fn the_transmitter_reads_active_only_while_bytes_leave_it() {
    let active = |body: Value| block(body).tx_active;
    assert_eq!(active(json!({"tx_bytes_per_s": 4096.0})), Some(true));
    assert_eq!(active(json!({"tx_bytes_per_s": 0.0})), Some(false));
    // A ground station measures no transmitter.
    assert_eq!(active(json!({})), None);
}

#[test]
fn the_width_and_monitor_mode_follow_the_radio_path() {
    let userspace = block(json!({
        "actual_channel": 149, "width_mhz": 40, "backend": "userspace",
        "peer_widths": 15, "adapter_injection_ok": true,
    }));
    assert_eq!(userspace.bandwidth_mhz, Some(40));
    assert_eq!(userspace.peer_widths, Some(15));
    // The userspace driver has no monitor mode to report.
    assert_eq!(userspace.monitor_active, None);

    // The kernel path reports no width of its own and runs 20 MHz.
    let kernel = block(json!({
        "actual_channel": 149, "width_mhz": null, "backend": "kernel",
        "adapter_injection_ok": true,
    }));
    assert_eq!(kernel.bandwidth_mhz, Some(20));
    assert_eq!(kernel.monitor_active, Some(true));
}
