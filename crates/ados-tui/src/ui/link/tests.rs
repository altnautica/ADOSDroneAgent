use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::app::{App, Slot, Tab, TabId};
use crate::model::ProfileRoutes;
use crate::poll::ResourceId;
use crate::ui::tests::{draw, feed, test_app};

fn land(app: &mut App, id: ResourceId, value: Value) {
    app.core.res.insert(
        id.clone(),
        Slot {
            value: Some(value),
            error: None,
            code: None,
            error_body: None,
            at: Instant::now(),
        },
    );
    app.tabs.link.on_resource(&mut app.core, &id);
}

fn app_for(profile: &str) -> App {
    let mut app = test_app();
    let status = json!({
        "version": "0.99.108", "device_name": "ados-x", "profile": profile,
        "paired": true, "mavlink": {"connected": false}
    });
    feed(&mut app, status, ProfileRoutes::default(), Duration::ZERO);
    app.activate_tab(TabId::Link);
    app
}

fn wfb(fec_recovered: u64) -> Value {
    json!({
        "state": "connected", "interface": "wlan1", "channel": 149, "actual_channel": 149,
        "frequency_mhz": 5745, "bandwidth_mhz": 20, "adapter": {"driver": "", "chipset": ""},
        "adapter_chipset": "RTL8812AU", "rssi_dbm": -52.0, "snr_db": 28.0, "noise_dbm": -80.0,
        "packets_received": 180, "loss_percent": 2.5, "fec_recovered": fec_recovered, "fec_failed": 0,
        "bitrate_kbps": 2000, "restart_count": 0, "tx_power_dbm": 5, "tx_power_max_dbm": 15,
        "mcs_index": 1, "regulatory_domain": "US", "link_diag": "healthy", "profile": "drone"
    })
}

#[test]
fn link_renders_the_wfb_card_trends_and_lora() {
    let mut app = app_for("drone");
    land(&mut app, ResourceId::Wfb, wfb(5));
    land(&mut app, ResourceId::Wfb, wfb(7));
    land(
        &mut app,
        ResourceId::Lora,
        json!({
            "present": true,
            "region": {"code": "IN", "name": "India", "band_mhz": [865.0, 867.0]},
            "channel": {"freq_mhz": 865.0625, "bw_khz": 125, "sf": 9, "erp_mw": 25.0, "max_erp_mw": 25.0},
            "tx_allowed": false, "blocked_reason": "duty_exhausted",
            "governor": {"rules": [{"kind": "duty_cycle", "limit_pct": 1.0, "used_pct": 0.123, "sub_band": "865.0-867.0"}]},
            "tx": {"frames": 10, "refused": 0}, "rx": {"frames": 4, "crc_errors": 0}
        }),
    );
    land(
        &mut app,
        ResourceId::LoraBeacons,
        json!({"beacons": [
            {"node_id": 7, "mode": "AUTO", "battery_pct": 81, "rssi_dbm": -95, "snr_db": 7.5, "received_at_ms": 0}
        ]}),
    );
    let text = draw(&mut app, 120, 40);
    for want in [
        "WFB radio",
        "CONNECTED",
        "wlan1 · RTL8812AU",
        "149 · 5745 MHz · 20 MHz wide",
        "MCS 1 · 5 of 15 dBm",
        "RSSI -52 dBm · SNR 28 dB",
        "loss 2.5 %",
        "recovered 7",
        "RSSI dBm · SNR dB",
        "Bitrate 2.00 Mbit/s",
        "LoRa",
        "IN India",
        "blocked: duty exhausted",
        "0.12 % of 1 %",
        "AUTO",
    ] {
        assert!(text.contains(want), "missing {want:?}\n{text}");
    }
}

#[test]
fn ground_station_shows_adapter_deltas_receiver_and_mesh() {
    let mut app = app_for("ground_station");
    let gs = |packets: u64| {
        json!({"state": "connected", "interface": "wlan1", "profile": "ground_station",
               "adapters": [{"iface": "wlan1", "role": "rxtx", "group": "g2", "rssi_dbm": [-50, -52],
                             "packets": packets, "lost": 3, "fec_rec": null}]})
    };
    land(&mut app, ResourceId::Wfb, gs(1000));
    land(&mut app, ResourceId::Wfb, gs(1250));
    land(
        &mut app,
        ResourceId::ReceiverCombined,
        json!({"fragments_after_dedup": 100, "fec_repaired": 2, "output_kbps": 4200, "up": true, "stale": false}),
    );
    land(
        &mut app,
        ResourceId::ReceiverCombined,
        json!({"fragments_after_dedup": 160, "fec_repaired": 5, "output_kbps": 4200, "up": true, "stale": false}),
    );
    land(
        &mut app,
        ResourceId::ReceiverRelays,
        json!({"relays": [], "stale": false}),
    );
    land(
        &mut app,
        ResourceId::Mesh,
        json!({
            "role": "receiver", "mesh_id": "ados-abc", "carrier": "raw", "up": true, "partition": false,
            "neighbors": [{"mac": "aa:bb:cc:dd:ee:ff", "iface": "adosmesh0", "tq": 255, "last_seen_ms": 0}]
        }),
    );
    let text = draw(&mut app, 120, 40);
    for want in [
        "Adapters",
        "rxtx  g2",
        "-50/-52",
        "+250",
        "+60",
        "+3",
        "4200 kbit/s",
        "aa:bb:cc:dd:ee:ff",
        "255",
        "ados-abc raw",
    ] {
        assert!(text.contains(want), "missing {want:?}\n{text}");
    }
}

#[test]
fn a_counter_that_went_backwards_shows_no_delta() {
    let mut app = app_for("ground_station");
    let gs = |packets: u64| {
        json!({"state": "connected", "profile": "ground_station",
               "adapters": [{"iface": "wlan1", "role": "rx", "packets": packets, "lost": 0}]})
    };
    land(&mut app, ResourceId::Wfb, gs(90_000));
    land(&mut app, ResourceId::Wfb, gs(12));
    let text = draw(&mut app, 120, 40);
    assert!(!text.contains("+18446744"), "{text}");
    assert!(!text.contains("+89988"), "{text}");
}

#[test]
fn leaving_the_tab_resets_counter_baselines() {
    let mut app = app_for("ground_station");
    let gs = |packets: u64| {
        json!({"state": "connected", "profile": "ground_station",
               "adapters": [{"iface": "wlan1", "role": "rx", "packets": packets, "lost": 0}]})
    };
    land(&mut app, ResourceId::Wfb, gs(1000));
    land(&mut app, ResourceId::Wfb, gs(1250));
    assert!(draw(&mut app, 120, 40).contains("+250"));

    app.tabs.link.on_deactivate(&mut app.core);
    land(&mut app, ResourceId::Wfb, gs(9000));
    let text = draw(&mut app, 120, 40);
    assert!(
        !text.contains("+7750"),
        "the gap must not read as one interval\n{text}"
    );
    land(&mut app, ResourceId::Wfb, gs(9100));
    assert!(draw(&mut app, 120, 40).contains("+100"));
}

#[test]
fn key_status_view_maps_each_state_and_hides_the_rest() {
    use super::radio::key_status_view;
    let cfg = |s: Value| json!({"hopping": {"enabled": true, "key_status": s}});
    assert_eq!(
        key_status_view(&cfg(json!("bound"))),
        Some(("bound", false))
    );
    assert_eq!(
        key_status_view(&cfg(json!("cold_start"))),
        Some(("waiting for key (cold start)", true))
    );
    assert_eq!(
        key_status_view(&cfg(json!("key_unavailable"))),
        Some(("key unavailable", true))
    );
    assert_eq!(key_status_view(&cfg(Value::Null)), None);
    assert_eq!(key_status_view(&cfg(json!("warp"))), None);
    assert_eq!(
        key_status_view(&json!({"hopping": {"enabled": true}})),
        None
    );
    assert_eq!(key_status_view(&json!({})), None);
}

#[test]
fn ground_station_card_shows_the_link_key_state() {
    let mut app = app_for("ground_station");
    let gs = json!({"state": "connected", "interface": "wlan1", "profile": "ground_station",
                    "adapters": [{"iface": "wlan1", "role": "rx", "packets": 1, "lost": 0}]});
    land(&mut app, ResourceId::Wfb, gs);
    let text = draw(&mut app, 120, 40);
    assert!(
        !text.contains("Link key"),
        "absent state stays hidden\n{text}"
    );

    land(
        &mut app,
        ResourceId::VideoConfig,
        json!({"hopping": {"enabled": true, "source": "listener", "key_status": "cold_start"}}),
    );
    let text = draw(&mut app, 120, 40);
    assert!(
        text.contains("Link key  waiting for key (cold start)"),
        "{text}"
    );
}

#[test]
fn ground_station_re_pairing_a_mis_keyed_drone_says_so() {
    const BANNER: &str =
        "Ground station is re-pairing: its drone is on the air with a different key.";
    let mut app = app_for("ground_station");
    let gs = |rearm: Value| {
        json!({"state": "searching", "interface": "wlan1", "profile": "ground_station",
               "link_diag": "mis_keyed", "pair_rearm": rearm})
    };
    land(
        &mut app,
        ResourceId::Wfb,
        gs(json!({"cause": "mis_keyed", "active": true, "at": 700, "episodes": 1})),
    );
    let text = draw(&mut app, 120, 40);
    assert!(text.contains(BANNER), "{text}");

    land(
        &mut app,
        ResourceId::Wfb,
        gs(json!({"cause": "mis_keyed", "active": false, "at": 700, "episodes": 1})),
    );
    let text = draw(&mut app, 120, 40);
    assert!(!text.contains(BANNER), "{text}");
}

#[test]
fn a_drone_says_its_delivered_fleet_slot_applies_after_landing() {
    let mut app = app_for("drone");
    let status = |outcome: &str| crate::poll::PollResult {
        setup: Ok(
            json!({"version": "0.99.108", "device_name": "ados-x", "profile": "drone",
                         "paired": true, "mavlink": {"connected": false}}),
        ),
        fc_status: None,
        status_full: Some(json!({"radioFleetApply": {
            "outcome": outcome, "fleetId": 7, "fleetSlot": 3, "unit": "ados-wfb-drone"}})),
        profile: ProfileRoutes::default(),
    };
    app.core
        .view
        .apply(status("deferred_armed"), Instant::now(), "12:00:00".into());
    let text = draw(&mut app, 120, 40);
    assert!(
        text.contains("New fleet slot 3 applies after landing."),
        "{text}"
    );

    app.core
        .view
        .apply(status("restart_failed"), Instant::now(), "12:00:01".into());
    let text = draw(&mut app, 120, 40);
    assert!(
        text.contains("Radio restart onto fleet slot 3 failed. Retrying."),
        "{text}"
    );

    app.core
        .view
        .apply(status("applied"), Instant::now(), "12:00:02".into());
    let text = draw(&mut app, 120, 40);
    assert!(!text.contains("fleet slot"), "{text}");
}

#[test]
fn the_radio_path_names_the_driver_and_only_once_reported() {
    use crate::model::link::Wfb;
    let path = |v: Value| super::radio::radio_path(&Wfb::from_value(&v));
    assert_eq!(path(json!({"state": "connected"})), None);
    assert_eq!(
        path(json!({"backend": "kernel"})).as_deref(),
        Some("kernel driver")
    );
    assert_eq!(
        path(json!({"backend": "userspace", "radiod_version": "0.3.1", "hop_us_last": 2400}))
            .as_deref(),
        Some("userspace driver 0.3.1 · retune 2.4 ms")
    );
}
