//! Keeps `schemas/fixtures/status-full/` in step with the route: one whole
//! `/api/status/full` body from a drone and one from a ground station, built by
//! the route's own block builders from the sidecar bodies the services write.
//!
//! `ados-capabilities-codegen` mirrors both files into Mission Control, whose
//! normaliser tests and demo seed read them. Regenerate with
//! `ADOS_BLESS_SCHEMAS=1 cargo test -p ados-control status_full_goldens`, then
//! run the codegen.

use std::path::PathBuf;

use ados_control_core::wfb_pair_state::PairStatus;
use ados_protocol::video_status::{build_video_block_with, PipelineSidecar};
use ados_protocol::wfb_status::{derive_wfb_status, radio_block_with_driver, WfbStatusConfig};

use super::presence::PresenceFlags;
use super::*;
use crate::routes::status::SystemHealth;
use crate::routes::video_streams::StreamLeg;

/// A drone on a pinned region whose transmitter is proven.
const DRONE_WFB_STATS: &str = r#"{
    "version": 4, "state": "connected", "link_state": "connected", "profile": "drone",
    "interface": "wlan1", "actual_channel": 149, "rendezvous_channel": 149,
    "operating_channel": 149, "reg_domain": "US", "reg_verified": true,
    "enabled_channels": [149, 153, 157, 161, 165],
    "reg_posture": {"mode": "region", "domain": "US", "strict": true},
    "rf_unverified": false, "adapter_chipset": "RTL8812EU", "adapter_injection_ok": true,
    "adapter_usb_speed_mbps": 480, "adapter_usb_degraded": false,
    "tx_power_dbm": 15, "tx_power_readback_dbm": 15.0, "tx_power_max_dbm": 20,
    "topology": "external_5v", "mcs_index": 3, "fec_k": 8, "fec_n": 12, "mcs_ladder_cap": 5,
    "channel_locked": true, "backend": "userspace", "radiod_version": "1.0.0",
    "hop_us_last": 900, "width_mhz": 20, "peer_widths": 15, "restart_count": 0,
    "hop_state": "locked", "paired": true, "paired_with_device_id": "ground-0001",
    "paired_at": "2026-01-01T00:00:00Z", "public_key_fingerprint": "0123456789abcdef",
    "auto_pair_enabled": true, "tx_zombie_kills": 0, "tx_video_stalled": false,
    "tx_video_stall_kills": 0, "tx_video_recvq_bytes": 0, "phy_muted": false,
    "tx_bytes_per_s": 750000.0, "valid_rx_packets_per_s": 312.0, "link_preset": "balanced",
    "adaptive_bitrate_enabled": true, "recommended_bitrate_kbps": 4000,
    "encoder_bitrate_kbps": 4000, "recommended_tier_idx": 0, "recommended_tier_name": "high",
    "sample_source": "peer", "measured_loss_percent": 0.4, "rssi_dbm": -44.0,
    "rssi_min": -46.0, "rssi_max": -43.0, "noise_dbm": -76.0, "snr_db": 32.0,
    "packets_received": 312, "link_diag": "healthy", "packets_all": 152340,
    "decrypt_errors": 0, "packets_bad": 0, "session_packets": 1, "packets_lost": 3,
    "fec_recovered": 1240, "fec_failed": 9, "bitrate_kbps": 4000, "loss_percent": 0.4,
    "timestamp": "2026-01-01T00:00:00Z", "uplink_plane": "control", "age_ms": 400
}"#;

/// A ground station decoding that drone with three receive adapters.
const GROUND_WFB_STATS: &str = r#"{
    "version": 4, "state": "connected", "link_state": "connected", "profile": "ground_station",
    "interface": "wlan1", "actual_channel": 149, "rendezvous_channel": 149,
    "operating_channel": 149, "reg_domain": "US", "reg_verified": true,
    "enabled_channels": [149, 153, 157, 161, 165],
    "reg_posture": {"mode": "region", "domain": "US", "strict": true},
    "rf_unverified": null, "adapter_chipset": "RTL8812EU", "adapter_injection_ok": true,
    "adapter_usb_speed_mbps": 480, "adapter_usb_degraded": false,
    "tx_power_dbm": 15, "tx_power_max_dbm": 20, "topology": "powered_hub",
    "mcs_index": 3, "bandwidth_mhz": 20, "rx_silent_seconds": 0.2, "rx_zombie_kills": 0,
    "acquire_state": "locked", "channel_locked": true, "valid_rx_packets_per_s": 312.0,
    "reacquire_kills": 0, "video_inbound_bytes_per_s": 500000.0, "backend": "kernel",
    "radiod_version": null, "hop_us_last": null, "rssi_dbm": -58.0, "noise_dbm": -90.0,
    "snr_db": 32.0, "packets_received": 312, "link_diag": "healthy", "packets_all": 152340,
    "decrypt_errors": 0, "packets_bad": 0, "session_packets": 1, "packets_lost": 3,
    "fec_recovered": 1240, "fec_failed": 9, "bitrate_kbps": 4000, "loss_percent": 0.4,
    "timestamp": "2026-01-01T00:00:00Z",
    "adapters": [
        {"iface": "wlan1", "mac": "02:00:00:00:01:01", "usb_path": "1-1.2",
         "driver": "rtl88x2eu", "role": "rxtx", "antenna": "omni-5.8", "tx_active": true,
         "rssi_dbm": [-48, -51], "packets": 120345, "lost": 1462, "fec_rec": null,
         "verified": true},
        {"iface": "wlan2", "mac": "02:00:00:00:01:02", "usb_path": "1-1.3",
         "driver": "rtl88x2eu", "role": "rx", "antenna": "lhcp-patch-5.8", "tx_active": false,
         "rssi_dbm": [-55, -57], "packets": 118904, "lost": 2903, "fec_rec": null,
         "verified": true},
        {"iface": "wlan3", "mac": "02:00:00:00:01:03", "usb_path": "1-1.4",
         "driver": "rtl88x2eu", "role": "rx", "antenna": null, "tx_active": false,
         "rssi_dbm": [-61, -63], "packets": 116988, "lost": 4819, "fec_rec": null,
         "verified": true}
    ],
    "diversity": {"rx_adapters": 3, "combined_loss_pct": 0.4, "best_single_loss_pct": 1.2}
}"#;

/// When the ground station last heard the drone's beacon.
const HEARD_UNIX: f64 = 1_767_225_600.0;

fn wfb_view(sidecar: &str) -> Option<Map<String, Value>> {
    let detail: Map<String, Value> = serde_json::from_str(sidecar).expect("a sidecar body");
    match derive_wfb_status(&detail, 0, &WfbStatusConfig::default()) {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// The body both nodes share; each golden overrides what differs.
fn body(profile: &str, wfb: &Option<Map<String, Value>>, video: Value) -> StatusFullResponse {
    StatusFullResponse {
        version: "0.0.0".to_string(),
        uptime_seconds: json!(3600.0),
        board: json!({"name": "Example SBC", "soc": "rk3588s", "arch": "aarch64", "tier": 4}),
        npu_tops: 6.0,
        has_accelerator: true,
        perception_tier: "local".to_string(),
        perception_offload_target: None,
        health: SystemHealth {
            cpu_percent: Some(24.0),
            memory_percent: Some(40.0),
            disk_percent: Some(30.0),
            temperature: Some(46.0),
            timestamp: "2026-01-01T00:00:00+00:00".to_string(),
        },
        fc_connected: false,
        fc_port: json!(""),
        sim: false,
        presence: PresenceFlags {
            clock: false,
            sensor_hub: false,
            gnss: false,
            capture_storage: false,
        },
        lora: false,
        fc_baud: json!(0),
        transport_open: false,
        mavlink_alive: false,
        heartbeat_age_s: Value::Null,
        fc_source: json!("none"),
        fc_link_hint: json!("none"),
        fc_reachable: false,
        fc_variant: Value::Null,
        fc_firmware: json!("unknown"),
        fc_command_down_gated: false,
        services: json!([
            {"name": "ados-control", "state": "active", "sub_state": "running",
             "task_done": false, "memory_mb": 24.0},
        ]),
        resources: json!({
            "cpu_percent": 24.0, "memory_percent": 40.0, "disk_percent": 30.0, "temperature": 46.0,
        }),
        video,
        telemetry: json!({}),
        mesh: json!({}),
        radio: radio_block_with_driver(wfb.as_ref(), Some("rtl88x2eu".to_string())),
        profile: profile.to_string(),
        role: None,
        runtime_mode: "native".to_string(),
        relay_secret_present: true,
        plugin_loopback_guard: "active".to_string(),
        fc_identity: Value::Null,
        neighbors: None,
        extras: Map::new(),
    }
}

fn drone() -> StatusFullResponse {
    let wfb = wfb_view(DRONE_WFB_STATS);
    let leg = |id: &str, role: &str, live: Option<bool>| StreamLeg {
        id: id.to_string(),
        role: role.to_string(),
        codec: "h264".to_string(),
        live,
    };
    let video = build_video_block_with(
        "drone",
        &wfb,
        true,
        stream_entries(vec![
            leg("main", "primary", Some(true)),
            leg("belly", "down", Some(false)),
        ]),
        PipelineSidecar {
            fresh: true,
            state: Some("streaming".to_string()),
            encoder: Some("ffmpeg".to_string()),
            encoder_hw: Some(true),
            encoder_forced_software: Some(false),
            ..PipelineSidecar::default()
        },
    );
    StatusFullResponse {
        fc_connected: true,
        fc_port: json!("/dev/ttyACM0"),
        fc_baud: json!(115200),
        transport_open: true,
        mavlink_alive: true,
        heartbeat_age_s: json!(0.4),
        fc_source: json!("serial"),
        fc_reachable: true,
        fc_firmware: json!("ardupilot"),
        ..body("drone", &wfb, video)
    }
}

fn ground_station() -> StatusFullResponse {
    let mut wfb = wfb_view(GROUND_WFB_STATS);
    insert_pair_identity(
        wfb.as_mut().unwrap(),
        &PairStatus {
            paired: true,
            awaiting_drone: false,
            peer: json!("drone-0001"),
            paired_at: Value::Null,
            fingerprint: json!("0123456789abcdef"),
            auto_pair_enabled: true,
            role: "gs",
        },
    );
    let video = build_video_block_with(
        "ground-station",
        &wfb,
        true,
        Vec::new(),
        PipelineSidecar::default(),
    );
    let dir = tempfile::tempdir().unwrap();
    let peers = dir.path().join("linked-peers.json");
    let sidecar = json!({"version": 1, "peers": [{
        "device_id": "drone-0001", "role": "drone", "channel": 149,
        "rssi_dbm": -55, "last_seen_unix": HEARD_UNIX, "slot": 1,
    }]});
    std::fs::write(&peers, sidecar.to_string()).unwrap();
    StatusFullResponse {
        role: Some("direct".to_string()),
        extras: read_linked_peers_in(&peers, HEARD_UNIX + 1.0)
            .into_iter()
            .collect(),
        ..body("ground-station", &wfb, video)
    }
}

fn render(status: StatusFullResponse) -> String {
    let value = serde_json::to_value(status).expect("the body serializes");
    serde_json::to_string_pretty(&value).expect("a JSON value") + "\n"
}

#[test]
fn status_full_goldens_are_current() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas/fixtures/status-full");
    let goldens = [
        ("drone.json", render(drone())),
        ("ground-station.json", render(ground_station())),
    ];
    if std::env::var("ADOS_BLESS_SCHEMAS").as_deref() == Ok("1") {
        std::fs::create_dir_all(&dir).expect("create the fixture dir");
        for (name, body) in &goldens {
            std::fs::write(dir.join(name), body).expect("write a golden body");
        }
        return;
    }
    for (name, body) in &goldens {
        assert!(
            std::fs::read_to_string(dir.join(name)).ok().as_ref() == Some(body),
            "schemas/fixtures/status-full/{name} is out of date; run \
             ADOS_BLESS_SCHEMAS=1 cargo test -p ados-control status_full_goldens"
        );
    }
}

#[test]
fn a_decoding_ground_station_reports_a_connected_link_and_a_playable_stream() {
    let gs = ground_station();
    assert_eq!(gs.radio.state, "connected");
    assert_eq!(gs.video["state"], json!("running"));
    assert_eq!(gs.video["whep_url"], json!("/whep"));
    assert_eq!(
        gs.extras["linked_peers"][0]["device_id"],
        json!("drone-0001")
    );
    // It measures no transmitter of its own.
    assert_eq!(gs.radio.tx_active, None);
    assert_eq!(gs.radio.adapters.len(), 3);
}
