use super::testing::{config, dongle, flight_radio, intel, mac, onboard, FakeHost};
use super::*;
use serde_json::json;

mod coexist;
mod liveness;
mod own_wifi;
mod passphrase;

fn find<'a>(rows: &'a [RadioStatus], id: &str) -> &'a RadioStatus {
    rows.iter().find(|r| r.id == id).unwrap()
}

/// `(id, channel, up)` of every radio.
fn state(m: &HostapdManager) -> Vec<(String, u16, bool)> {
    m.radios(true)
        .into_iter()
        .map(|r| (r.id, r.channel, r.up))
        .collect()
}

fn up(id: &str, channel: u16) -> (String, u16, bool) {
    (id.to_string(), channel, true)
}

/// Two passes: the first starts what is missing, the second sees it on the air.
async fn settle(m: &mut HostapdManager) {
    m.tick(true, None, false).await;
    m.tick(true, None, false).await;
}

#[tokio::test]
async fn two_dongles_serve_one_network_on_two_channels() {
    let host = FakeHost::new(vec![
        dongle("wlan2", 2),
        dongle("wlan1", 3),
        intel("wlp2s0"),
    ]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;

    assert_eq!(state(&m), [up("a", 36), up("b", 149)]);
    assert_eq!(
        host.active(),
        [
            "ados-dnsmasq-gs.service",
            "ados-hostapd@a.service",
            "ados-hostapd@b.service"
        ]
    );
    let expected = "\
interface=wlan2
bridge=br-ados
driver=nl80211
bssid=00:c0:ca:00:00:02
ssid=ADOS-GS-58C2
country_code=US
ieee80211d=1
hw_mode=a
channel=36
ieee80211n=1
ht_capab=[LDPC][HT40+][SHORT-GI-20][SHORT-GI-40][TX-STBC][RX-STBC1][MAX-AMSDU-7935]
ieee80211ac=1
vht_capab=[MAX-MPDU-11454][RXLDPC][SHORT-GI-80][TX-STBC-2BY1][RX-STBC-1][MAX-A-MPDU-LEN-EXP7][RX-ANTENNA-PATTERN][TX-ANTENNA-PATTERN]
vht_oper_chwidth=1
vht_oper_centr_freq_seg0_idx=42
wmm_enabled=1
max_num_sta=13
no_probe_resp_if_max_sta=1
ap_max_inactivity=30
ap_isolate=1
auth_algs=1
macaddr_acl=0
ignore_broadcast_ssid=0
wpa=2
wpa_passphrase=altnautica
wpa_key_mgmt=WPA-PSK
wpa_pairwise=CCMP
rsn_pairwise=CCMP
";
    assert_eq!(host.conf("a"), expected);
    // The other radio differs in the adapter and the channel, nothing else: a
    // client turned away by one joins the other.
    let other = expected
        .replace("wlan2", "wlan1")
        .replace("00:00:02", "00:00:03")
        .replace("channel=36", "channel=149")
        .replace("seg0_idx=42", "seg0_idx=155");
    assert_eq!(host.conf("b"), other);

    // Nothing left to do: a steady hotspot sees no command but the looks.
    host.changes();
    m.tick(true, None, false).await;
    assert_eq!(host.changes(), Vec::<String>::new());
}

#[cfg(unix)]
#[tokio::test]
async fn the_configs_hold_a_secret_and_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let mut m = host.manager(json!({}));
    m.tick(true, None, false).await;
    let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(host.path("hostapd").join("a.conf")), 0o600);
    assert_eq!(mode(host.path("dnsmasq-gs.conf")), 0o644);
}

/// The one that matters in flight: a dongle that is pulled, or dies, takes
/// nothing with it, keeps its place, and serves again when it is back, under
/// whatever name the kernel gives it.
#[tokio::test]
async fn an_unplugged_dongle_leaves_the_other_alone_and_returns_by_itself() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    host.changes();

    host.unplug("wlan1");
    settle(&mut m).await;
    let rows = m.radios(true);
    assert_eq!(rows.len(), 2, "the missing radio is still listed");
    assert!(!find(&rows, "a").up && find(&rows, "a").iface.is_none());
    assert!(find(&rows, "a")
        .error
        .as_deref()
        .unwrap()
        .contains("plugged in"));
    assert_eq!((find(&rows, "b").channel, find(&rows, "b").up), (149, true));
    let changes = host.changes();
    assert_eq!(changes, ["systemctl stop ados-hostapd@a.service"]);

    host.plug(dongle("wlan7", 1));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36), up("b", 149)]);
    assert!(host.conf("a").contains("interface=wlan7\n"));
    let changes = host.changes();
    assert!(
        changes
            .iter()
            .all(|c| !c.contains("@b") && !c.contains("wlan2")),
        "the healthy radio was touched: {changes:?}"
    );
}

#[tokio::test]
async fn a_spare_dongle_steps_in_for_a_lost_one() {
    let host = FakeHost::new(vec![
        dongle("wlan1", 1),
        dongle("wlan2", 2),
        dongle("wlan3", 3),
    ]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert_eq!(
        state(&m),
        [up("a", 36), up("b", 149)],
        "two radios, one spare"
    );

    host.unplug("wlan1");
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36), up("b", 149)]);
    assert!(host.conf("a").contains("interface=wlan3\n"));
}

#[tokio::test]
async fn a_single_dongle_is_one_hotspot() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), intel("wlp2s0")]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);
}

/// A computer's own card cannot host in 5 GHz, so it takes over in 2.4 GHz only
/// where there was never anything better, not while the dongles are away.
#[tokio::test]
async fn a_2ghz_only_adapter_serves_only_when_it_is_all_there_is() {
    let host = FakeHost::new(vec![intel("wlp2s0")]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 6)]);
    let conf = host.conf("a");
    assert!(conf.contains("hw_mode=g\n") && conf.contains("channel=6\n"));
    assert!(!conf.contains("ieee80211ac") && !conf.contains("HT40"));
    let row = &m.radios(true)[0];
    assert_eq!((row.width_mhz, row.standard.as_str()), (20, "n"));

    let host = FakeHost::new(vec![dongle("wlan1", 1), intel("wlp2s0")]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    host.unplug("wlan1");
    settle(&mut m).await;
    assert!(!m.any_up(), "{:?}", state(&m));
}

#[tokio::test]
async fn an_onboard_chip_is_asked_only_for_what_it_can_do() {
    let host = FakeHost::new(vec![onboard("wlan0"), flight_radio("wlan1")]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);
    let conf = host.conf("a");
    assert!(conf.contains("ht_capab=[HT40+][SHORT-GI-20][SHORT-GI-40]\n"));
    assert!(conf.contains("vht_capab=[SHORT-GI-80]\n"));
}

#[tokio::test]
async fn configured_radios_follow_their_adapter_not_its_name() {
    let radios = json!({"ssid": "ADOS-GS-FIELD", "radios": [
        {"id": "near", "match": "1-2", "channel": 157, "width_mhz": 40, "max_stations": 8},
        {"id": "far", "match": mac(1).to_uppercase(), "channel": 6},
        {"id": "gone", "match": "3-1", "channel": 44},
    ]});
    let host = FakeHost::new(vec![dongle("wlan5", 1), dongle("wlan0", 2)]);
    let mut m = host.manager(radios);
    settle(&mut m).await;
    let near = host.conf("near");
    for line in [
        "interface=wlan0",
        "ssid=ADOS-GS-FIELD",
        "channel=157",
        "vht_oper_chwidth=0",
        "max_num_sta=8",
    ] {
        assert!(near.contains(&format!("{line}\n")), "{line}: {near}");
    }
    assert!(near.contains("[HT40+]"));
    assert!(host.conf("far").contains("interface=wlan5\n"));
    assert!(host.conf("far").contains("hw_mode=g\n"));
    let rows = m.radios(true);
    assert_eq!(
        find(&rows, "gone").error.as_deref(),
        Some("The Wi-Fi adapter 3-1 is not plugged in")
    );
    assert!(find(&rows, "near").up && find(&rows, "far").up);
}

#[tokio::test]
async fn two_radios_can_trade_adapters() {
    let radios = |a: &str, b: &str| {
        json!({"radios": [
            {"id": "a", "match": a, "channel": 36},
            {"id": "b", "match": b, "channel": 149},
        ]})
    };
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    let mut m = host.manager(radios("1-1", "1-2"));
    settle(&mut m).await;
    host.changes();
    m.configure(config(radios("1-2", "1-1")));
    settle(&mut m).await;
    assert!(host.conf("a").contains("interface=wlan2\n"));
    assert_eq!(state(&m), [up("a", 36), up("b", 149)]);
    // Both let go before either takes the other's adapter.
    let changes = host.changes();
    let last_stop = changes.iter().rposition(|c| c.contains(" stop ")).unwrap();
    let first_start = changes.iter().position(|c| c.contains(" start ")).unwrap();
    assert!(last_stop < first_start, "{changes:?}");
}

#[tokio::test]
async fn a_radio_removed_from_the_config_is_stopped_and_forgotten() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    m.configure(config(json!({"radios": [{"id": "b", "channel": 149}]})));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("b", 149)]);
    assert!(
        host.conf("b").contains("interface=wlan2\n"),
        "b kept its own"
    );
    assert_eq!(host.conf("a"), "");
    assert!(!host
        .active()
        .contains(&"ados-hostapd@a.service".to_string()));
}

#[tokio::test]
async fn a_radio_that_cannot_serve_says_why() {
    let host = FakeHost::new(vec![
        flight_radio("wlan0"),
        intel("wlp2s0"),
        dongle("wlan1", 1),
    ]);
    let mut m = host.manager(json!({"radios": [
        {"id": "a", "match": "1-9", "channel": 36},
        {"id": "b", "match": "00:c0:ca:00:00:28", "channel": 36},
        {"id": "c", "match": "1-1", "channel": 52},
        {"id": "d", "match": "1-1", "channel": 149},
        {"id": "e", "match": mac(1), "channel": 36},
    ]}));
    settle(&mut m).await;
    let rows = m.radios(true);
    for (id, says) in [
        ("a", "flight radio"),
        ("b", "not open to this Wi-Fi adapter (country US)"),
        ("c", "radar"),
        ("e", "already uses"),
    ] {
        let error = find(&rows, id).error.as_deref().unwrap();
        assert!(error.contains(says), "{id}: {error}");
        assert!(!find(&rows, id).up);
    }
    assert!(find(&rows, "d").up, "the good one still serves");
    assert_eq!(host.conf("a"), "", "the flight radio gets no config");
}

#[tokio::test]
async fn width_and_standard_are_narrowed_to_what_works() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), onboard("wlan0")]);
    let run = |radio: serde_json::Value| {
        let mut m = host.manager(json!({ "radios": [radio] }));
        async move {
            settle(&mut m).await;
            m.radios(true).remove(0)
        }
    };
    let ax = run(json!({"id": "a", "match": "1-1", "channel": 36, "standard": "ax"})).await;
    assert_eq!((ax.standard.as_str(), ax.width_mhz), ("ax", 80));
    let conf = host.conf("a");
    assert!(conf.contains("ieee80211ax=1\nhe_oper_chwidth=1\nhe_oper_centr_freq_seg0_idx=42\n"));
    // The onboard chip has no 802.11ax.
    let old =
        run(json!({"id": "a", "match": "00:c0:ca:00:00:29", "channel": 36, "standard": "ax"}))
            .await;
    assert_eq!(old.standard, "ac");
    assert!(!host.conf("a").contains("ieee80211ax"));
    // The last channel has no neighbour, and 802.11n stops at 40 MHz.
    let last = run(json!({"id": "a", "match": "1-1", "channel": 165})).await;
    assert_eq!(last.width_mhz, 20);
    let n = run(json!({"id": "a", "match": "1-1", "channel": 36, "standard": "n"})).await;
    assert_eq!(n.width_mhz, 40);
    assert!(!host.conf("a").contains("ieee80211ac"));
}

/// A machine with no country lists all of 5 GHz as listen-only. That must not
/// read as "this dongle cannot host".
#[tokio::test]
async fn a_machine_without_a_country_is_given_one_first() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    host.set_country("00");
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);
    // One that is set belongs to the flight radio's side.
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    host.set_country("DE");
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert!(!host.changes().iter().any(|c| c.starts_with("iw reg set")));
}

/// A restart of the network daemon must not drop every drone on the hotspot.
#[tokio::test]
async fn a_new_daemon_adopts_the_radios_that_are_on_the_air() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    settle(&mut host.manager(json!({}))).await;
    host.unplug("wlan1");
    host.changes();
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert!(
        find(&m.radios(true), "b").up,
        "the one that stayed keeps its id and channel: {:?}",
        state(&m)
    );
    assert_eq!(
        host.changes().iter().filter(|c| c.contains("@b")).count(),
        0
    );
}

#[tokio::test]
async fn switching_off_takes_everything_down_once() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert!(host.bridge_up());
    m.tick(false, None, false).await;
    assert!(host.active().is_empty() && !host.bridge_up());
    let row = &m.radios(false)[0];
    assert!(
        !row.up && row.error.is_none(),
        "off is not a fault: {row:?}"
    );
    host.changes();
    m.tick(false, None, false).await;
    assert_eq!(host.changes(), Vec::<String>::new());
}

/// NetworkManager is kept off the hotspot's adapters, the unplugged one
/// included, and gets them back when the hotspot goes off.
#[tokio::test]
async fn networkmanager_is_kept_off_the_adapters_in_use() {
    let host = FakeHost::new(vec![
        dongle("wlan1", 1),
        dongle("wlan2", 2),
        intel("wlp2s0"),
    ]);
    let dropin = || {
        std::fs::read_to_string(host.path("nm").join("90-ados-hotspot.conf")).unwrap_or_default()
    };
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    let line = format!(
        "match-device=interface-name:br-ados;mac:{};mac:{}\nmanaged=0\n",
        mac(1),
        mac(2)
    );
    assert!(dropin().contains(&line), "{}", dropin());
    let changes = host.changes();
    assert!(changes.contains(&"nmcli device set wlan1 managed no".to_string()));
    assert!(changes.contains(&"nmcli general reload conf".to_string()));

    host.unplug("wlan1");
    settle(&mut m).await;
    assert!(dropin().contains(&line), "a pulled dongle is expected back");
    m.tick(false, None, false).await;
    assert_eq!(dropin(), "");
    assert!(host
        .changes()
        .contains(&"nmcli device set wlan2 managed yes".to_string()));
}

#[tokio::test]
async fn a_radio_in_use_as_a_client_is_never_taken() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    host.join("wlan1", true);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36)]);
    assert!(host.conf("a").contains("interface=wlan2\n"));
    assert!(m.client_uplink_active());

    // A join in progress has its radio even before it is connected.
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    m.tick(true, Some("wlan1"), false).await;
    m.tick(true, Some("wlan1"), false).await;
    let rows = m.radios(true);
    assert!(!find(&rows, "a").up && find(&rows, "b").up);
    // Given back, it serves again.
    settle(&mut m).await;
    assert_eq!(state(&m), [up("a", 36), up("b", 149)]);
}

/// Just after a boot the machine's own Wi-Fi is still connecting. An adapter the
/// hotspot held before is the hotspot's; any other is left alone for a while.
#[tokio::test]
async fn a_boot_leaves_the_machines_own_wifi_time_to_connect() {
    let host = FakeHost::new(vec![onboard("wlan0")]);
    let mut m = host.manager_with_grace(Duration::from_secs(3600));
    m.configure(config(json!({})));
    settle(&mut m).await;
    assert!(!m.any_up());
    assert!(!m.client_uplink_active(), "waiting is not a client link");

    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    settle(&mut host.manager(json!({}))).await;
    let mut m = host.manager_with_grace(Duration::from_secs(3600));
    m.configure(config(json!({})));
    m.tick(true, None, false).await;
    assert!(m.all_up(), "the hotspot's own dongle does not wait");
}

#[tokio::test]
async fn sharing_the_uplink_restarts_only_the_dhcp_server() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    host.changes();
    m.configure(HotspotConfig {
        share_uplink: true,
        ..config(json!({}))
    });
    m.tick(true, None, false).await;
    assert_eq!(
        host.changes(),
        ["systemctl restart ados-dnsmasq-gs.service"]
    );
}
