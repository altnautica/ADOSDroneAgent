use super::*;
use crate::cmd::testing::ScriptedRunner;
use crate::cmd::CmdOut;
use serde_json::json;

fn mgr(dir: &std::path::Path, runner: Arc<ScriptedRunner>) -> WifiClientManager {
    WifiClientManager::with_paths(
        "wlan0",
        runner,
        dir.to_path_buf(),
        dir.join("ap-was-enabled"),
        dir.join("ground-station-wifi-client.json"),
    )
}

#[tokio::test]
async fn join_refuses_with_no_station_interface() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    let mut m = mgr(dir.path(), Arc::clone(&runner));
    m.station = Box::new(|| None);
    let res = m.join("SomeAP", Some("password1"), true).await;
    assert_eq!(res["error"], "no_station_interface");
    assert!(runner.recorded().is_empty(), "nothing ran");
}

/// An onboard radio that registered after the daemon started was never used:
/// joins failed, the router saw no Wi-Fi uplink, and the setup AP came up on
/// the radio carrying the client link.
#[tokio::test]
async fn a_radio_that_registers_late_is_used_without_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    let mut m = mgr(dir.path(), Arc::clone(&runner));
    let radio: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let seen = Arc::clone(&radio);
    m.station = Box::new(move || seen.lock().unwrap().clone());
    assert_eq!(m.get_iface(), "");
    assert!(!m.is_up().await);

    *radio.lock().unwrap() = Some("wlan1".to_string());
    assert_eq!(m.get_iface(), "wlan1");
    let joined = m.join("NetA", None, false).await;
    assert_eq!(joined["joined"], true, "{joined}");
    let connect = runner
        .recorded()
        .into_iter()
        .find(|c| c.iter().any(|a| a == "connect"))
        .expect("a connect ran");
    assert_eq!(connect.last().map(String::as_str), Some("wlan1"));
    assert!(dir.path().join("ados-wlan1.lock").exists());
}

/// The radio's own report outranks whatever name the station resolved to.
#[tokio::test]
async fn join_refuses_the_interface_the_flight_radio_took() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    let mut m = mgr(dir.path(), Arc::clone(&runner));
    std::fs::write(
        dir.path().join(ados_protocol::paths::WFB_STATS_JSON),
        r#"{"interface":"wlan0"}"#,
    )
    .unwrap();
    let res = m.join("NetA", None, true).await;
    assert_eq!(res["error"], "station_is_wfb_radio");
    assert!(runner.recorded().is_empty(), "nothing ran");
}

fn inactive() -> CmdOut {
    CmdOut {
        rc: 3,
        stdout: String::new(),
        stderr: String::new(),
    }
}

/// A manager on a node whose hotspot uses the station's only radio.
fn mgr_on_hotspot_radio(dir: &std::path::Path, runner: Arc<ScriptedRunner>) -> WifiClientManager {
    let mut m = mgr(dir, runner);
    m.hosting = |iface| (iface == "wlan0").then(|| "ados-hostapd@a.service".to_string());
    m
}

/// The interface the hotspot was told to leave alone.
fn claimed(dir: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(dir.join("ap-was-enabled")).ok()
}

#[tokio::test]
async fn a_taken_radio_goes_back_to_the_hotspot_only_on_leaving() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    let mut m = mgr_on_hotspot_radio(dir.path(), Arc::clone(&runner));
    assert_eq!(m.join("NetA", None, true).await["joined"], true);
    assert_eq!(claimed(dir.path()).as_deref(), Some("wlan0\n"));
    // Switching networks: the hotspot is down now, and the claim stays.
    runner.push(inactive()); // is-active
    assert_eq!(m.join("NetB", None, false).await["joined"], true);
    assert_eq!(claimed(dir.path()).as_deref(), Some("wlan0\n"));
    // The joined network went away: status reports no active SSID (the
    // scripted runner answers every status query with empty output).
    let res = m.leave().await.unwrap();
    assert_eq!(res["left"], false);
    assert_eq!(claimed(dir.path()), None);
    assert!(!m.holds_lock());
}

#[tokio::test]
async fn a_link_that_will_not_come_down_is_not_reported_as_left() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    let mut m = mgr_on_hotspot_radio(dir.path(), Arc::clone(&runner));
    assert_eq!(m.join("NetA", None, true).await["joined"], true);
    // status(): still on the network; then both ways of dropping it fail.
    runner.push(CmdOut {
        rc: 0,
        stdout: "yes:NetA:AA\\:BB\\:CC:70:WPA2\n".to_string(),
        stderr: String::new(),
    });
    runner.push(CmdOut::failed(0, "")); // ip addr
    runner.push(CmdOut::failed(0, "")); // ip route
    runner.push(CmdOut::failed(10, "not found")); // connection down
    runner.push(CmdOut::failed(1, "not authorized")); // device disconnect
    assert_eq!(m.leave().await, Err("not authorized".to_string()));
    // The radio is still a station: the hotspot must not start on top of it.
    assert!(m.holds_lock() && claimed(dir.path()).is_some());
}

#[tokio::test]
async fn a_failed_join_gives_the_radio_back() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(1, "no network with SSID")); // nmcli connect
    let mut m = mgr(dir.path(), runner);
    let res = m.join("BadAP", Some("pw"), false).await;
    assert_eq!(res["error"], "no network with SSID");
    assert_eq!(claimed(dir.path()), None);
    assert!(!m.holds_lock());
    // last_ssid was never persisted (config file absent).
    assert!(!dir.path().join("ground-station-wifi-client.json").exists());
}

#[test]
fn flock_is_held_in_struct_and_blocks_a_second_holder() {
    let dir = tempfile::tempdir().unwrap();
    let r1 = Arc::new(ScriptedRunner::new());
    let mut m1 = mgr(dir.path(), r1);
    // Acquire on m1 → held.
    assert!(m1.acquire_lock("wlan0"));
    assert!(m1.holds_lock());

    // A second manager pointed at the SAME lock path cannot acquire while
    // m1 holds it. (Separate fd → flock contention is observed.)
    let r2 = Arc::new(ScriptedRunner::new());
    let mut m2 = mgr(dir.path(), r2);
    assert!(
        !m2.acquire_lock("wlan0"),
        "second holder must fail while m1 holds"
    );
    assert!(!m2.holds_lock());

    // Release m1 → m2 can now take it.
    m1.release_lock();
    assert!(!m1.holds_lock());
    assert!(m2.acquire_lock("wlan0"), "lock is free after m1 released");
    assert!(m2.holds_lock());
}

#[test]
fn client_config_save_is_byte_exact_indent2_plus_newline() {
    let dir = tempfile::tempdir().unwrap();
    let m = mgr(dir.path(), Arc::new(ScriptedRunner::new()));
    m.save_client_config(&ClientConfig {
        enabled_on_boot: false,
        last_ssid: Some("MyAP".to_string()),
    });
    let body = std::fs::read_to_string(dir.path().join("ground-station-wifi-client.json")).unwrap();
    assert_eq!(
        body,
        "{\n  \"enabled_on_boot\": false,\n  \"last_ssid\": \"MyAP\"\n}\n"
    );
    // No torn tmp.
    assert!(!dir
        .path()
        .join("ground-station-wifi-client.json.tmp")
        .exists());
    // Round-trips.
    let loaded = m.load_client_config();
    assert_eq!(loaded.last_ssid.as_deref(), Some("MyAP"));
}

#[tokio::test]
async fn join_refuses_when_ap_active_and_not_forced() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut {
        rc: 0,
        stdout: "active\n".to_string(),
        stderr: String::new(),
    }); // is-active → active
    let mut m = mgr_on_hotspot_radio(dir.path(), runner);
    let res = m.join("SomeAP", Some("pw"), false).await;
    assert_eq!(res["joined"], false);
    assert_eq!(res["error"], "station_busy_ap_active");
    // Did NOT take the lock on the refusal path.
    assert!(!m.holds_lock());
}

#[tokio::test]
async fn successful_join_keeps_lock_until_leave() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(0, "")); // nmcli --ask connect ok
    runner.push(CmdOut {
        rc: 0,
        stdout: "MyAP:wlan0\n".to_string(),
        stderr: String::new(),
    }); // connection show --active → active conn name on wlan0
    runner.push(CmdOut::failed(0, "")); // powersave nmcli
    runner.push(CmdOut::failed(0, "")); // powersave iw
                                        // status(): wifi list + ip addr + ip route.
    runner.push(CmdOut {
        rc: 0,
        stdout: "yes:MyAP:AA\\:BB\\:CC:70:WPA2\n".to_string(),
        stderr: String::new(),
    });
    runner.push(CmdOut {
        rc: 0,
        stdout: "    inet 192.168.5.20/24 scope global wlan0\n".to_string(),
        stderr: String::new(),
    });
    runner.push(CmdOut {
        rc: 0,
        stdout: "default via 192.168.5.1 dev wlan0\n".to_string(),
        stderr: String::new(),
    });
    let m_runner = Arc::clone(&runner);
    let mut m = mgr(dir.path(), runner);
    let res = m.join("MyAP", Some("secret"), false).await;
    assert_eq!(res["joined"], true);
    assert_eq!(res["ip"], "192.168.5.20");
    // Lock is still held after a successful join.
    assert!(m.holds_lock());
    // last_ssid persisted.
    let cfg = m.load_client_config();
    assert_eq!(cfg.last_ssid.as_deref(), Some("MyAP"));

    // The passphrase is NEVER in any recorded argv (it would otherwise be
    // readable in /proc/<pid>/cmdline). It travels on stdin instead.
    let calls = m_runner.recorded();
    assert!(
        !calls.iter().any(|c| c.iter().any(|a| a == "secret")),
        "passphrase leaked into argv: {calls:?}"
    );
    // The connect call used --ask (interactive-secret mode) and did NOT
    // carry a `password` argument.
    let connect = calls
        .iter()
        .find(|c| c.iter().any(|a| a == "connect"))
        .expect("a connect call was recorded");
    assert!(connect.iter().any(|a| a == "--ask"));
    assert!(!connect.iter().any(|a| a == "password"));
    // The secret WAS fed on stdin for that call (trailing newline included).
    let stdins = m_runner.recorded_stdins();
    assert!(
        stdins.iter().any(|s| s == b"secret\n"),
        "passphrase was not supplied on stdin"
    );
}

#[tokio::test]
async fn open_network_join_sends_no_stdin_and_no_password_arg() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(0, "")); // nmcli connect ok (open, no secret)
    runner.push(CmdOut {
        rc: 0,
        stdout: "OpenNet:wlan0\n".to_string(),
        stderr: String::new(),
    }); // connection show --active
    runner.push(CmdOut::failed(0, "")); // powersave nmcli
    runner.push(CmdOut::failed(0, "")); // powersave iw
    runner.push(CmdOut {
        rc: 0,
        stdout: "yes:OpenNet:AA\\:BB\\:CC:70:\n".to_string(),
        stderr: String::new(),
    }); // wifi list
    runner.push(CmdOut {
        rc: 0,
        stdout: "    inet 192.168.9.5/24 scope global wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip addr
    runner.push(CmdOut {
        rc: 0,
        stdout: "default via 192.168.9.1 dev wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip route
    let m_runner = Arc::clone(&runner);
    let mut m = mgr(dir.path(), runner);
    let res = m.join("OpenNet", None, false).await;
    assert_eq!(res["joined"], true);
    // No `--ask`, no `password`, and no stdin payload for an open network.
    let connect = m_runner
        .recorded()
        .into_iter()
        .find(|c| c.iter().any(|a| a == "connect"))
        .expect("a connect call was recorded");
    assert!(!connect.iter().any(|a| a == "--ask"));
    assert!(!connect.iter().any(|a| a == "password"));
    assert!(
        m_runner.recorded_stdins().iter().all(|s| s.is_empty()),
        "open-network join must not feed any stdin"
    );
}

#[tokio::test]
async fn powersave_runs_both_toggles_after_a_successful_connect() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(0, "")); // nmcli --ask connect ok
    runner.push(CmdOut {
        rc: 0,
        stdout: "HomeWifi:wlan0\n".to_string(),
        stderr: String::new(),
    }); // connection show --active
    runner.push(CmdOut::failed(0, "")); // powersave nmcli modify
    runner.push(CmdOut::failed(0, "")); // powersave iw
    runner.push(CmdOut {
        rc: 0,
        stdout: "yes:HomeWifi:AA\\:BB\\:CC:70:WPA2\n".to_string(),
        stderr: String::new(),
    }); // wifi list
    runner.push(CmdOut {
        rc: 0,
        stdout: "    inet 192.168.1.50/24 scope global wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip addr
    runner.push(CmdOut {
        rc: 0,
        stdout: "default via 192.168.1.1 dev wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip route
    let m_runner = Arc::clone(&runner);
    let mut m = mgr(dir.path(), runner);
    let res = m.join("HomeWifi", Some("secret"), false).await;
    assert_eq!(res["joined"], true);

    let calls = m_runner.recorded();
    // Both the connection-level (nmcli) and the runtime (iw) power-save
    // toggles fired.
    let nm_ps = vec![
        "nmcli".to_string(),
        "connection".to_string(),
        "modify".to_string(),
        "HomeWifi".to_string(),
        "802-11-wireless.powersave".to_string(),
        "2".to_string(),
    ];
    let iw_ps = vec![
        "iw".to_string(),
        "dev".to_string(),
        "wlan0".to_string(),
        "set".to_string(),
        "power_save".to_string(),
        "off".to_string(),
    ];
    assert!(calls.contains(&nm_ps), "nmcli powersave toggle missing");
    assert!(calls.contains(&iw_ps), "iw powersave toggle missing");

    // Both toggles come AFTER the connect (the radio must be associated
    // before NM has a connection to modify).
    let connect_idx = calls
        .iter()
        .position(|c| c.iter().any(|a| a == "connect"))
        .expect("a connect call");
    let iw_idx = calls.iter().position(|c| *c == iw_ps).expect("iw toggle");
    let nm_idx = calls.iter().position(|c| *c == nm_ps).expect("nm toggle");
    assert!(iw_idx > connect_idx, "iw toggle ran before connect");
    assert!(nm_idx > connect_idx, "nmcli toggle ran before connect");
}

#[tokio::test]
async fn powersave_toggle_failure_is_nonfatal_to_the_join() {
    // A power-save toggle that fails (driver does not support it) must not
    // fail an otherwise-good join.
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(0, "")); // nmcli --ask connect ok
    runner.push(CmdOut {
        rc: 0,
        stdout: "HomeWifi:wlan0\n".to_string(),
        stderr: String::new(),
    }); // connection show --active
    runner.push(CmdOut::failed(1, "not supported")); // powersave nmcli FAILS
    runner.push(CmdOut::failed(1, "not supported")); // powersave iw FAILS
    runner.push(CmdOut {
        rc: 0,
        stdout: "yes:HomeWifi:AA\\:BB\\:CC:70:WPA2\n".to_string(),
        stderr: String::new(),
    }); // wifi list
    runner.push(CmdOut {
        rc: 0,
        stdout: "    inet 192.168.1.50/24 scope global wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip addr
    runner.push(CmdOut {
        rc: 0,
        stdout: "default via 192.168.1.1 dev wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip route
    let mut m = mgr(dir.path(), runner);
    let res = m.join("HomeWifi", Some("secret"), false).await;
    // The join still succeeds and the lock is held.
    assert_eq!(res["joined"], true);
    assert_eq!(res["ip"], "192.168.1.50");
    assert!(m.holds_lock());
}

#[tokio::test]
async fn failed_connect_skips_powersave_entirely() {
    // When the connect itself fails, no power-save toggle is attempted (the
    // failure path restores any AP and releases the lock before returning).
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(1, "No network with SSID 'HomeWifi' found")); // connect FAILS
    let m_runner = Arc::clone(&runner);
    let mut m = mgr(dir.path(), runner);
    let res = m.join("HomeWifi", Some("secret"), false).await;
    assert_eq!(res["joined"], false);
    // Neither power-save toggle was issued.
    let calls = m_runner.recorded();
    assert!(
        !calls
            .iter()
            .any(|c| c.iter().any(|a| a == "802-11-wireless.powersave")),
        "nmcli powersave was issued after a failed connect"
    );
    assert!(
        !calls.iter().any(|c| c.iter().any(|a| a == "power_save")),
        "iw powersave was issued after a failed connect"
    );
    // And no status() probe ran either (no wifi list call recorded).
    assert!(
        !calls.iter().any(|c| c.iter().any(|a| a == "list")),
        "status() ran after a failed connect"
    );
}

#[tokio::test]
async fn powersave_targets_resolved_active_connection_not_ssid() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(0, "")); // nmcli --ask connect ok
    runner.push(CmdOut {
        rc: 0,
        // NM auto-named the connection differently from the SSID.
        stdout: "MyAP 1:wlan0\nWired connection 1:eth0\n".to_string(),
        stderr: String::new(),
    }); // connection show --active
    runner.push(CmdOut::failed(0, "")); // powersave nmcli
    runner.push(CmdOut::failed(0, "")); // powersave iw
    runner.push(CmdOut {
        rc: 0,
        stdout: "yes:MyAP:AA\\:BB\\:CC:70:WPA2\n".to_string(),
        stderr: String::new(),
    }); // wifi list
    runner.push(CmdOut {
        rc: 0,
        stdout: "    inet 192.168.5.20/24 scope global wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip addr
    runner.push(CmdOut {
        rc: 0,
        stdout: "default via 192.168.5.1 dev wlan0\n".to_string(),
        stderr: String::new(),
    }); // ip route
    let m_runner = Arc::clone(&runner);
    let mut m = mgr(dir.path(), runner);
    let res = m.join("MyAP", Some("secret"), false).await;
    assert_eq!(res["joined"], true);
    // The `connection modify` call targets the resolved active name
    // ("MyAP 1"), not the SSID ("MyAP").
    let modify = m_runner
        .recorded()
        .into_iter()
        .find(|c| c.iter().any(|a| a == "modify"))
        .expect("a connection modify call was recorded");
    assert!(
        modify.iter().any(|a| a == "MyAP 1"),
        "powersave modify did not target the resolved connection name: {modify:?}"
    );
    assert!(!modify.iter().any(|a| a == "MyAP"));
}

#[tokio::test]
async fn set_autoconnect_rejects_an_empty_name() {
    let dir = tempfile::tempdir().unwrap();
    let m = mgr(dir.path(), Arc::new(ScriptedRunner::new()));
    let res = m.set_autoconnect("", true).await;
    assert_eq!(
        res,
        json!({"autoconnect": false, "name": "", "error": "name_required"})
    );
}

#[tokio::test]
async fn set_autoconnect_enables_via_nmcli_modify_yes() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(0, "")); // nmcli modify ok
    let m_runner = Arc::clone(&runner);
    let m = mgr(dir.path(), runner);
    let res = m.set_autoconnect("HomeNet", true).await;
    assert_eq!(
        res,
        json!({"autoconnect": true, "name": "HomeNet", "error": null})
    );
    // The exact nmcli args: modify <name> connection.autoconnect yes.
    let call = &m_runner.recorded()[0];
    assert_eq!(
        call,
        &vec![
            "nmcli",
            "connection",
            "modify",
            "HomeNet",
            "connection.autoconnect",
            "yes",
        ]
    );
}

#[tokio::test]
async fn set_autoconnect_disables_via_nmcli_modify_no() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(0, "")); // nmcli modify ok
    let m_runner = Arc::clone(&runner);
    let m = mgr(dir.path(), runner);
    let res = m.set_autoconnect("HomeNet", false).await;
    assert_eq!(
        res,
        json!({"autoconnect": false, "name": "HomeNet", "error": null})
    );
    let call = &m_runner.recorded()[0];
    assert_eq!(call.last().map(String::as_str), Some("no"));
}

#[tokio::test]
async fn set_autoconnect_surfaces_the_nmcli_error() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(10, "unknown connection 'Nope'")); // nmcli fails
    let m = mgr(dir.path(), runner);
    let res = m.set_autoconnect("Nope", true).await;
    // The intended autoconnect value is still echoed; the error is the
    // trimmed stderr.
    assert_eq!(res["autoconnect"], json!(true));
    assert_eq!(res["name"], json!("Nope"));
    assert_eq!(res["error"], json!("unknown connection 'Nope'"));
}

#[tokio::test]
async fn set_autoconnect_falls_back_to_nmcli_failed_on_empty_streams() {
    let dir = tempfile::tempdir().unwrap();
    let runner = Arc::new(ScriptedRunner::new());
    runner.push(CmdOut::failed(1, "")); // nonzero, no stderr/stdout
    let m = mgr(dir.path(), runner);
    let res = m.set_autoconnect("Net", false).await;
    assert_eq!(res["error"], json!("nmcli_failed"));
}

#[tokio::test]
async fn forgetting_every_network_deletes_the_wifi_profiles_by_uuid() {
    let runner = ScriptedRunner::new();
    runner.push(CmdOut {
        rc: 0,
        stdout: "aaa-1:802-11-wireless:Home\nbbb-2:802-3-ethernet:Wired connection 1\nccc-3:802-11-wireless:Home\nddd-4:loopback:lo\n".to_string(),
        stderr: String::new(),
    });
    assert_eq!(forget_all_networks(&runner).await, Ok(2));
    let deleted: Vec<String> = runner.recorded()[1..].iter().map(|c| c.join(" ")).collect();
    assert_eq!(
        deleted,
        [
            "nmcli connection delete uuid aaa-1",
            "nmcli connection delete uuid ccc-3",
        ]
    );
}

#[tokio::test]
async fn a_network_that_will_not_go_is_named_after_the_rest_are_deleted() {
    let runner = ScriptedRunner::new();
    runner.push(CmdOut {
        rc: 0,
        stdout: "aaa-1:802-11-wireless:Home\nccc-3:802-11-wireless:Field\n".to_string(),
        stderr: String::new(),
    });
    runner.push(CmdOut::failed(4, "not authorized"));
    let err = forget_all_networks(&runner).await.unwrap_err();
    assert!(err.contains("Home") && !err.contains("Field"), "{err}");
    assert_eq!(runner.recorded().len(), 3);

    // No NetworkManager: nothing is saved, so nothing failed.
    let runner = ScriptedRunner::new();
    runner.push(CmdOut::failed(1, "No such file or directory (os error 2)"));
    assert_eq!(forget_all_networks(&runner).await, Ok(0));
}
