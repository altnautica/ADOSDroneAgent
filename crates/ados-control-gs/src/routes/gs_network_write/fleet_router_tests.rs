use super::*;

const GS: Ipv4Addr = Ipv4Addr::new(192, 168, 50, 10);

/// A station at [`GS`] with nothing saved, on a server.
fn site(dir: &Path) -> Site {
    let config = dir.join("config.yaml");
    std::fs::write(&config, "agent:\n  name: base\n").unwrap();
    Site {
        config,
        passphrase: dir.join("fleet-router-passphrase"),
        personal: false,
        ports: vec![WiredPort {
            name: "eno1".into(),
            mac: "02:00:00:00:00:0a".into(),
            carrier: true,
            addrs: vec![(GS, Ipv4Addr::new(255, 255, 255, 0))],
        }],
        drones: 0,
        invited: None,
    }
}

fn enable() -> FleetRouterUpdate {
    FleetRouterUpdate {
        enabled: Some(true),
        ssid: Some("Field".into()),
        passphrase: Some("correct horse".into()),
        interface: None,
    }
}

async fn refusal(response: Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let code = body["detail"]["error"]["code"].as_str().unwrap();
    (status, code.to_string())
}

fn saved(site: &Site) -> Value {
    let text = std::fs::read_to_string(&site.config).unwrap();
    serde_norway::from_str(&text).unwrap()
}

#[test]
fn a_router_that_is_entered_is_found_and_its_passphrase_is_never_answered() {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path());
    assert_eq!(site.view().unwrap().problem, None, "it is switched off");
    let (view, commands) = put_at(&site, enable()).unwrap();
    assert!(view.enabled && view.passphrase_set);
    assert_eq!((view.addr, view.iface.as_deref()), (Some(GS), Some("eno1")));
    assert!(view.problem.is_none() && view.warnings.is_empty());
    assert!(!serde_json::to_string(&view).unwrap().contains("correct"));
    assert!(commands.is_empty(), "a server is on the network already");
    let config = saved(&site);
    assert_eq!(config["agent"]["name"], "base");
    assert!(!config.to_string().contains("correct"));
    assert!(config["host"].is_null());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&site.passphrase).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }
}

#[test]
fn a_personal_computer_is_opened_to_the_network_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let site = Site {
        personal: true,
        ..site(dir.path())
    };
    let off = FleetRouterUpdate {
        enabled: Some(false),
        ..enable()
    };
    assert!(put_at(&site, off).unwrap().1.is_empty());
    assert!(saved(&site)["host"].is_null());
    let (_, commands) = put_at(&site, enable()).unwrap();
    assert_eq!(saved(&site)["host"]["share_on_lan"], true);
    assert!(!commands.is_empty(), "the listeners have to be bound again");

    // Closed again behind the router's back.
    let open = std::fs::read_to_string(&site.config).unwrap();
    std::fs::write(
        &site.config,
        open.replace("share_on_lan: true", "share_on_lan: false"),
    )
    .unwrap();
    assert!(site
        .view()
        .unwrap()
        .problem
        .unwrap()
        .contains("answers only itself"));
    assert_eq!(put_at(&site, enable()).unwrap().0.problem, None);
    let off = FleetRouterUpdate {
        enabled: Some(false),
        ..FleetRouterUpdate::default()
    };
    assert_eq!(put_at(&site, off).unwrap().0.warnings, [STILL_SHARED]);
}

#[tokio::test]
async fn what_drones_could_not_join_with_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path());
    let refused = |edit: fn(&mut FleetRouterUpdate)| {
        let mut update = enable();
        edit(&mut update);
        put_at(&site, update).unwrap_err()
    };
    for response in [
        refused(|u| u.ssid = None),
        refused(|u| u.ssid = Some("x".repeat(33))),
        refused(|u| u.passphrase = Some(String::new())),
        refused(|u| u.passphrase = Some("short".into())),
        refused(|u| u.interface = Some("eno1".into())),
    ] {
        let said = refusal(response).await;
        assert_eq!(said, (400, "E_ROUTER_INVALID_CONFIG".to_string()));
    }
    assert!(!site.passphrase.exists());
    assert!(saved(&site)["network"].is_null());
}

#[tokio::test]
async fn a_save_that_fails_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path());
    put_at(&site, enable()).unwrap();
    // No config is written without its lock, and a folder is in the lock's way.
    let lock = ados_config::store::lock_path_for(&site.config);
    let _ = std::fs::remove_file(&lock);
    std::fs::create_dir(&lock).unwrap();
    let update = FleetRouterUpdate {
        passphrase: Some("another horse".into()),
        ..enable()
    };
    let said = refusal(put_at(&site, update).unwrap_err()).await;
    assert_eq!(said, (500, "E_ROUTER_SAVE_FAILED".to_string()));
    assert_eq!(
        passphrase_at(&site.passphrase).as_deref(),
        Some("correct horse")
    );
}

/// One operator renames the router while another switches it off.
#[test]
fn two_saves_at_once_lose_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let site = site(dir.path());
    for round in 0..20 {
        put_at(&site, enable()).unwrap();
        let renamed = FleetRouterUpdate {
            ssid: Some(format!("Field {round}")),
            passphrase: Some(format!("another horse {round}")),
            ..FleetRouterUpdate::default()
        };
        let off = FleetRouterUpdate {
            enabled: Some(false),
            ..FleetRouterUpdate::default()
        };
        std::thread::scope(|s| {
            s.spawn(|| put_at(&site, renamed).unwrap());
            s.spawn(|| put_at(&site, off).unwrap());
        });
        let view = site.view().unwrap();
        assert_eq!((view.enabled, view.ssid), (false, format!("Field {round}")));
        let kept = passphrase_at(&site.passphrase).unwrap();
        assert_eq!(kept, format!("another horse {round}"));
    }
}

#[test]
fn drones_left_behind_and_a_moved_station_are_warned_of() {
    let dir = tempfile::tempdir().unwrap();
    let site = Site {
        drones: 3,
        ..site(dir.path())
    };
    put_at(&site, enable()).unwrap();
    let (same, _) = put_at(&site, enable()).unwrap();
    assert!(same.warnings.is_empty(), "nothing they need has changed");
    let rekey = FleetRouterUpdate {
        passphrase: Some("another horse".into()),
        ..FleetRouterUpdate::default()
    };
    let (view, _) = put_at(&site, rekey).unwrap();
    assert_eq!(view.ssid, "Field", "what is absent stays");
    assert_eq!(view.warnings.len(), 1);
    assert!(view.warnings[0].contains("The 3 drones") && view.warnings[0].contains("the router"));

    let moved = Site {
        invited: Some(Ipv4Addr::new(192, 168, 50, 9)),
        ..site
    };
    assert_eq!(
        moved.view().unwrap().warnings,
        ["This computer's address on the router changed from 192.168.50.9 to 192.168.50.10. Reserve 192.168.50.9 for it in the router."]
    );
}

#[test]
fn a_cable_that_is_out_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let mut site = site(dir.path());
    put_at(&site, enable()).unwrap();
    site.ports[0].carrier = false;
    let view = site.view().unwrap();
    assert_eq!((view.addr, view.iface), (None, None));
    assert!(view.problem.unwrap().contains("Check the cable"));
}
