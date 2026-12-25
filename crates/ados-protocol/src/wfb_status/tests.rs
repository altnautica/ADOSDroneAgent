use super::*;
use std::time::{Duration, Instant};

#[test]
fn the_channel_table_covers_both_sub_bands_including_forty_and_forty_four() {
    // 40 and 44 are the regression: the radio block carried a second table
    // that omitted them, so a link on either rendered a null `freqMhz` in the
    // GCS beside a status body reporting the right frequency.
    assert_eq!(get_channel(36).unwrap().frequency_mhz, 5180);
    assert_eq!(get_channel(40).unwrap().frequency_mhz, 5200);
    assert_eq!(get_channel(44).unwrap().frequency_mhz, 5220);
    assert_eq!(get_channel(48).unwrap().frequency_mhz, 5240);
    assert_eq!(get_channel(165).unwrap().frequency_mhz, 5825);
    assert!(get_channel(1).is_none());
    for ch in STANDARD_CHANNELS {
        assert_eq!(ch.bandwidth_mhz, 20);
    }
}

#[test]
fn an_absent_stats_file_degrades_to_the_bare_base() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = WfbStatusConfig {
        channel: 149,
        ..Default::default()
    };
    let body = build_status_from_stats_file_at(&cfg, &dir.path().join("wfb-stats.json"));
    let obj = body.as_object().unwrap();
    assert_eq!(obj["state"], json!("absent"));
    assert_eq!(obj["channel"], json!(149));
    assert_eq!(
        obj["actual_channel"],
        Value::Null,
        "no producer, no live channel"
    );
    // The bare base carries no finalize legs.
    assert!(!obj.contains_key("bitrate_mbps"));
    assert_eq!(obj["frequency_mhz"], json!(0));
}

#[test]
fn a_fresh_stats_file_merges_and_finalizes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wfb-stats.json");
    std::fs::write(
        &path,
        r#"{"state":"connected","interface":"wlan1","actual_channel":40,"bitrate_kbps":4057,"rssi_dbm":-40.0}"#,
    )
    .unwrap();
    let body = build_status_from_stats_file_at(&WfbStatusConfig::default(), &path);
    let obj = body.as_object().unwrap();
    assert_eq!(obj["state"], json!("connected"));
    // Channel 40 resolves through the one table.
    assert_eq!(obj["frequency_mhz"], json!(5200));
    assert_eq!(obj["bandwidth_mhz"], json!(20));
    assert_eq!(obj["bitrate_mbps"], json!(4.057));
}

#[test]
fn a_stale_stats_file_keeps_the_identity_and_drops_every_live_reading() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wfb-stats.json");
    std::fs::write(
        &path,
        r#"{"state":"connected","link_state":"connected","actual_channel":149,"paired":true,
            "rf_unverified":false,"rssi_dbm":-48.0,"packets_received":598,"bitrate_kbps":4057,
            "loss_percent":0.4,"link_diag":"healthy","tx_bytes_per_s":900.0,
            "adapters":[{"iface":"wlan1"}]}"#,
    )
    .unwrap();
    let now = std::time::SystemTime::now();
    // Too old, and an mtime ahead of the clock (an unprovable age), read alike.
    for modified in [
        now - Duration::from_millis(crate::paths::WFB_STATS_MAX_AGE_MS + 5_000),
        now + Duration::from_secs(600),
    ] {
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let body = build_status_from_stats_file_at(&WfbStatusConfig::default(), &path);
        assert_eq!(body["state"], json!("stale"));
        assert_eq!(body["link_state"], json!("stale"));
        for key in [
            "rssi_dbm",
            "packets_received",
            "bitrate_kbps",
            "bitrate_mbps",
            "loss_percent",
            "link_diag",
            "rf_unverified",
            "tx_bytes_per_s",
        ] {
            assert_eq!(body[key], Value::Null, "{key} outlived its writer");
        }
        assert_eq!(body["actual_channel"], json!(149));

        let block = build_radio_block(body.as_object());
        assert_eq!(block.state, "stale");
        assert!(block.paired);
        assert_eq!(block.rf_unverified, None);
        assert_eq!(block.tx_active, None);
        assert!(block.adapters.is_empty());
    }
}

#[test]
fn a_stored_event_older_than_the_ceiling_reads_stale() {
    let mut detail = Map::new();
    detail.insert("state".to_string(), json!("connected"));
    detail.insert("rssi_dbm".to_string(), json!(-48.0));
    let at = |ts_us: i64| derive_wfb_status(&detail, ts_us, &WfbStatusConfig::default());
    assert_eq!(at(now_unix_micros())["state"], json!("connected"));

    let stale = at(now_unix_micros() - WFB_STALE_AGE_US - 1);
    assert_eq!(stale["state"], json!("stale"));
    assert_eq!(stale["rssi_dbm"], Value::Null);

    // A zero timestamp means "no event age known" and must not flip.
    assert_eq!(at(0)["state"], json!("connected"));
}

#[test]
fn a_regulatory_reading_is_served_inside_its_window_and_falls_due_after_it() {
    // The radio panel polls this route about once a second and each poll
    // used to fork `iw` twice, inline, on the reactor. One reading serves
    // the window; past it the reading falls due so a real domain change
    // reaches the body rather than being pinned to whatever was true at
    // boot.
    let cache = RegDomainCache::new();
    let t0 = Instant::now();

    // Nothing read yet: the honest unknown, and a refresh is due.
    assert_eq!(
        cache.peek_at(t0, REG_DOMAIN_TTL),
        (REG_DOMAIN_UNKNOWN.to_string(), true)
    );

    cache.store_at(t0, "US".to_string());
    let t1 = t0 + Duration::from_secs(1);
    assert_eq!(cache.peek_at(t1, REG_DOMAIN_TTL), ("US".to_string(), false));
    assert_eq!(cache.peek_at(t1, REG_DOMAIN_TTL), ("US".to_string(), false));

    // Past the window the held reading is still served — a stale country is
    // better than a blank one, and it is a value this process did read —
    // but it is marked due so the refresh is scheduled.
    let t2 = t0 + REG_DOMAIN_TTL;
    assert_eq!(cache.peek_at(t2, REG_DOMAIN_TTL), ("US".to_string(), true));

    // A changed domain is served as soon as it is read, and a failed read
    // stores as the honest unknown rather than holding the last good answer
    // forever.
    cache.store_at(t2, "IN".to_string());
    assert_eq!(cache.peek_at(t2, REG_DOMAIN_TTL), ("IN".to_string(), false));
    cache.store_at(t2, REG_DOMAIN_UNKNOWN.to_string());
    assert_eq!(
        cache.peek_at(t2, REG_DOMAIN_TTL),
        (REG_DOMAIN_UNKNOWN.to_string(), false)
    );
}

#[test]
fn only_one_refresh_is_in_flight_at_a_time() {
    // A burst of concurrent polls past the TTL must schedule one `iw`, not
    // one per request: the whole point of moving the read off the caller's
    // path is that a poll storm cannot multiply into a fork storm.
    let cache = RegDomainCache::new();
    assert!(cache.claim_refresh());
    assert!(!cache.claim_refresh());
    assert!(!cache.claim_refresh());
    cache.release_refresh();
    assert!(cache.claim_refresh());
}

#[test]
fn regulatory_domain_never_spawns_on_the_callers_thread() {
    // Off a tokio runtime there is nothing to spawn onto, so the answer is
    // the honest unknown. The property under test is that the fallback is
    // NOT an inline fork: this assertion holds on a host where `iw reg get`
    // would have answered "US".
    assert_eq!(regulatory_domain(), REG_DOMAIN_UNKNOWN);
}

#[test]
fn the_reg_get_parse_reads_a_country_a_global_domain_and_nothing_else() {
    assert_eq!(parse_reg_get("global\ncountry US: DFS-FCC\n"), "global");
    assert_eq!(parse_reg_get("country US: DFS-FCC\n"), "US");
    assert_eq!(parse_reg_get("  country IN: DFS-ETSI\n"), "IN");
    // A country line with no code is not a domain.
    assert_eq!(parse_reg_get("country : DFS-FCC\n"), REG_DOMAIN_UNKNOWN);
    assert_eq!(parse_reg_get(""), REG_DOMAIN_UNKNOWN);
    assert_eq!(parse_reg_get("phy#0\n\tband 1:\n"), REG_DOMAIN_UNKNOWN);
}

#[test]
fn a_node_with_no_radio_reports_no_signal_measurement_at_all() {
    // A node with no adapter, no producer and no sample must not serve a
    // complete, credible weak link.
    let base = wfb_base_block(&WfbStatusConfig::default());
    for key in ["rssi_dbm", "noise_dbm", "snr_db"] {
        assert_eq!(base.get(key), Some(&Value::Null), "{key} is fabricated");
    }
    let block = build_radio_block(Some(&base));
    assert_eq!(block.state, "absent");
    assert_eq!(
        (block.rssi_dbm, block.noise_dbm, block.snr_db),
        (None, None, None)
    );

    // A real producer still overwrites the nulls on merge, including a
    // genuine 0.0 dB SNR, which is a measurement and must survive.
    let mut merged = base;
    merged.insert("rssi_dbm".to_string(), json!(-62.0));
    merged.insert("noise_dbm".to_string(), json!(-94.0));
    merged.insert("snr_db".to_string(), json!(0.0));
    let live = build_radio_block(Some(&merged));
    assert_eq!(
        (live.rssi_dbm, live.noise_dbm, live.snr_db),
        (Some(-62.0), Some(-94.0), Some(0.0))
    );
}
