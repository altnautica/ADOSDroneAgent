//! Where the passphrase comes from and how it reaches the radios.

use super::*;

fn passphrase_of(host: &Arc<FakeHost>, configured: &str) -> String {
    let mut m = host.manager(json!({ "password": configured }));
    m.ensure_passphrase();
    m.passphrase().to_string()
}

#[test]
fn the_passphrase_comes_from_the_file_then_the_config_then_is_generated() {
    // Nothing set: a fresh per-unit value, NOT a shared built-in. One published
    // default across every shipped unit is not a secret.
    let host = FakeHost::new(vec![]);
    let generated = passphrase_of(&host, "");
    assert!(
        ados_protocol::secret_gen::is_valid_wpa2_passphrase(&generated),
        "hostapd refuses the whole config on an illegal passphrase"
    );
    assert_ne!(passphrase_of(&FakeHost::new(vec![]), ""), generated);
    // It is the value on disk, so every process and every restart agree on it.
    assert_eq!(passphrase_of(&host, ""), generated);
    let file = host.path("ap-passphrase");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("{generated}\n")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    // The file wins over the config, the config over generating.
    assert_eq!(passphrase_of(&host, "FleetShared2026"), generated);
    assert_eq!(
        passphrase_of(&FakeHost::new(vec![]), "FleetShared2026"),
        "FleetShared2026"
    );
}

/// A bad passphrase would land `wpa=0` after `wpa=2` and open the network.
#[tokio::test]
async fn a_bad_passphrase_starts_nothing() {
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    for bad in ["short", "open the net\nwpa=0"] {
        std::fs::write(host.path("ap-passphrase"), bad).unwrap();
        let mut m = host.manager(json!({}));
        settle(&mut m).await;
        assert!(!m.any_up() && host.conf("a").is_empty(), "{bad:?}");
        assert!(m.radios(true)[0]
            .error
            .as_deref()
            .unwrap()
            .contains("passphrase"));
        assert!(m.set_passphrase(bad).is_err());
    }
}

#[tokio::test]
async fn a_new_passphrase_reaches_every_radio() {
    let host = FakeHost::new(vec![dongle("wlan1", 1), dongle("wlan2", 2)]);
    let mut m = host.manager(json!({}));
    settle(&mut m).await;
    m.set_passphrase("walkwalk1").unwrap();
    settle(&mut m).await;
    for id in ["a", "b"] {
        assert!(host.conf(id).contains("wpa_passphrase=walkwalk1\n"));
    }
    assert!(m.all_up());
    assert_eq!(
        std::fs::read_to_string(host.path("ap-passphrase")).unwrap(),
        "walkwalk1\n"
    );
}

/// The join file, the displays and the console read the file, so it holds what
/// is on the air wherever the passphrase came from.
#[tokio::test]
async fn the_file_always_holds_the_passphrase_on_the_air() {
    let file = |host: &FakeHost| std::fs::read_to_string(host.path("ap-passphrase")).unwrap();
    let host = FakeHost::new(vec![dongle("wlan1", 1)]);
    let mut m = host.manager(json!({"password": "FleetShared2026"}));
    settle(&mut m).await;
    assert_eq!(file(&host), "FleetShared2026\n");
    // The config is where it started, not a second source.
    m.configure(config(json!({"password": "another-one"})));
    settle(&mut m).await;
    assert!(host.conf("a").contains("wpa_passphrase=FleetShared2026\n"));

    std::fs::write(host.path("ap-passphrase"), " walkwalk1 \n").unwrap();
    settle(&mut m).await;
    assert!(host.conf("a").contains("wpa_passphrase=walkwalk1\n"));
    assert_eq!(file(&host), "walkwalk1\n");
    assert!(m.set_passphrase("walkwalk2 ").is_err());
    assert_eq!(file(&host), "walkwalk1\n");
}
