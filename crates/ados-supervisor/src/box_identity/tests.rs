//! A card in the box it was set up in, and in others.

use std::sync::Mutex;

use ados_protocol::fleet_join::default_hostname;
use ados_protocol::identity::default_node_name;
use tempfile::TempDir;

use super::*;

const OLD: &str = "4e7a083410f5";
const PORT_A: &str = "d8:3a:dd:00:00:0a";
const PORT_B: &str = "d8:3a:dd:00:00:0b";

#[derive(Default)]
struct FakeMachine {
    hostname: Mutex<String>,
    radio_forgotten: Mutex<bool>,
    stopped: Mutex<Vec<String>>,
}

#[async_trait]
impl Machine for FakeMachine {
    fn hostname(&self) -> String {
        self.hostname.lock().unwrap().clone()
    }
    async fn set_hostname(&self, name: &str) {
        *self.hostname.lock().unwrap() = name.into();
    }
    async fn forget_assigned_radio(&self) {
        *self.radio_forgotten.lock().unwrap() = true;
    }
    async fn stop_tunnel(&self, unit: &str) {
        self.stopped.lock().unwrap().push(unit.into());
    }
}

/// A card, and the box it is in.
struct Card {
    dir: TempDir,
    files: BoxFiles,
    machine: FakeMachine,
}

const CONFIG: &str = "\
agent:
  device_id: 4e7a083410f5
  name: ados-4e7a0834
  profile: drone
video:
  wfb:
    channel: 161
    fleet_id: 7
    fleet_slot: 3
    paired_at: '2026-11-20T00:00:00+00:00'
    paired_with_device_id: ground-0001
    auto_pair_enabled: false
network:
  hotspot:
    password: chosen by hand
remote_access:
  cloudflare:
    enabled: true
";

/// The files a reset leaves alone, under `etc/ados`.
const KEPT: &[&str] = &["fleet-join.json", "plugin-config.json", "mesh/role"];

fn card() -> Card {
    let dir = tempfile::tempdir().unwrap();
    let etc = dir.path().join("etc/ados");
    let files = BoxFiles {
        device_id: etc.join("device-id"),
        hardware: hardware_file(&etc.join("device-id")),
        env: etc.join("env"),
        config: etc.join("config.yaml"),
        system_etc: dir.path().join("etc"),
        var_lib: dir.path().join("var"),
        wfb_keys: etc.join("wfb"),
        etc,
    };
    let write = |path: &Path, body: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    for path in files.issued() {
        write(&path, "x");
    }
    for folder in files.issued_dirs() {
        write(&folder.join("one"), "x");
    }
    for name in ["mesh/id", "mesh/psk.key"].iter().chain(KEPT) {
        write(&files.etc.join(name), "x");
    }
    write(&files.device_id, &format!("{OLD}\n"));
    write(&files.config, CONFIG);
    write(
        &files.env,
        &format!("ADOS_DEVICE_ID={OLD}\nADOS_RUN_DIR=/run/ados\n"),
    );
    let machine = FakeMachine::default();
    *machine.hostname.lock().unwrap() = default_hostname(OLD).unwrap();
    Card {
        dir,
        files,
        machine,
    }
}

impl Card {
    /// Put the card in a box with this serial number and these built-in ports.
    fn insert(&self, serial: Option<&str>, ports: &[&str]) -> HardwareSources {
        let root = self.dir.path().join("sys");
        let _ = std::fs::remove_dir_all(&root);
        let sources = HardwareSources {
            device_tree: root.join("dt"),
            dmi: root.join("dmi"),
            net: root.join("net"),
        };
        std::fs::create_dir_all(&sources.device_tree).unwrap();
        if let Some(serial) = serial {
            std::fs::write(
                sources.device_tree.join("serial-number"),
                format!("{serial}\0"),
            )
            .unwrap();
        }
        for (n, mac) in ports.iter().enumerate() {
            add_port(&sources, &format!("eth{n}"), mac, "0");
        }
        sources
    }

    async fn boot(&self, sources: &HardwareSources) -> Outcome {
        check_at(&self.files, sources, Duration::ZERO, &self.machine).await
    }

    fn id(&self) -> String {
        std::fs::read_to_string(&self.files.device_id)
            .unwrap()
            .trim()
            .to_string()
    }

    fn is_untouched(&self) -> bool {
        self.id() == OLD
            && self.files.issued().iter().all(|p| p.exists())
            && std::fs::read_to_string(&self.files.config).unwrap() == CONFIG
    }
}

/// A built-in wired port as sysfs shows it.
fn add_port(sources: &HardwareSources, name: &str, mac: &str, assigned: &str) {
    let port = sources.net.join(name);
    let device = sources.net.with_file_name(format!("device-{name}"));
    let driver = sources.net.with_file_name("drivers").join("macb");
    for dir in [&port, &device, &driver] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::os::unix::fs::symlink(&driver, device.join("driver")).unwrap();
    std::os::unix::fs::symlink(&device, port.join("device")).unwrap();
    for (file, body) in [
        ("type", "1"),
        ("address", mac),
        ("addr_assign_type", assigned),
    ] {
        std::fs::write(port.join(file), format!("{body}\n")).unwrap();
    }
}

#[tokio::test]
async fn the_first_start_records_the_box_and_changes_nothing() {
    let card = card();
    let home = card.insert(Some("10000000abcdef01"), &[PORT_A]);
    assert_eq!(card.boot(&home).await, Outcome::Recorded);
    assert!(card.files.hardware.exists() && card.is_untouched());
    for _ in 0..3 {
        assert_eq!(card.boot(&home).await, Outcome::Same);
    }
    assert!(card.is_untouched());
}

#[tokio::test]
async fn a_copied_card_becomes_a_box_of_its_own_once() {
    let card = card();
    card.boot(&card.insert(Some("10000000abcdef01"), &[PORT_A]))
        .await;
    let other = card.insert(Some("10000000abcdef02"), &[PORT_B]);
    let Outcome::Reset { old, new } = card.boot(&other).await else {
        panic!("a copy was not noticed");
    };
    assert_eq!((old.as_str(), new.as_str()), (OLD, card.id().as_str()));
    assert_ne!(new, OLD);

    for path in card.files.issued().iter().chain(&card.files.issued_dirs()) {
        assert!(!path.exists(), "{}", path.display());
    }
    assert!(!card.files.etc.join("mesh/psk.key").exists());
    for name in KEPT {
        assert!(card.files.etc.join(name).exists(), "{name}");
    }
    let config = std::fs::read_to_string(&card.files.config).unwrap();
    assert!(config.contains(&new) && !config.contains(OLD));
    assert!(config.contains(&default_node_name(&new)));
    for gone in ["fleet_slot", "fleet_id", "paired", "auto_pair"] {
        assert!(!config.contains(gone), "{gone}: {config}");
    }
    assert!(config.contains("channel: 161") && config.contains("chosen by hand"));
    assert!(config.contains("enabled: false"), "the tunnel is off");
    assert_eq!(*card.machine.stopped.lock().unwrap(), ["cloudflared"]);
    assert_eq!(
        std::fs::read_to_string(&card.files.env).unwrap(),
        format!("ADOS_DEVICE_ID={new}\nADOS_RUN_DIR=/run/ados\n")
    );
    assert_eq!(Some(card.machine.hostname()), default_hostname(&new));
    assert!(*card.machine.radio_forgotten.lock().unwrap());

    assert_eq!(card.boot(&other).await, Outcome::Same);
    assert_eq!(card.id(), new);
}

#[tokio::test]
async fn a_name_somebody_chose_survives() {
    let card = card();
    *card.machine.hostname.lock().unwrap() = "field-drone".into();
    let config = CONFIG.replace("ados-4e7a0834", "North");
    std::fs::write(&card.files.config, config).unwrap();
    card.boot(&card.insert(Some("10000000abcdef01"), &[])).await;
    card.boot(&card.insert(Some("10000000abcdef02"), &[])).await;
    assert_ne!(card.id(), OLD);
    assert_eq!(card.machine.hostname(), "field-drone");
    let config = std::fs::read_to_string(&card.files.config).unwrap();
    assert!(config.contains("name: North"));
}

#[tokio::test]
async fn a_box_that_cannot_be_read_is_left_alone() {
    let card = card();
    assert_eq!(
        card.boot(&card.insert(None, &[])).await,
        Outcome::Unknown,
        "nothing to record"
    );
    card.boot(&card.insert(Some("10000000abcdef01"), &[PORT_A]))
        .await;
    assert_eq!(card.boot(&card.insert(None, &[])).await, Outcome::Unknown);
    // Identifiers every unit of a model shares say nothing either.
    for junk in [
        "0000000000000000",
        "Default string",
        "To Be Filled By O.E.M.",
    ] {
        let sources = card.insert(Some(junk), &[]);
        assert_eq!(card.boot(&sources).await, Outcome::Unknown, "{junk}");
    }
    assert!(card.is_untouched());
}

#[tokio::test]
async fn one_shared_identifier_is_the_same_box() {
    let card = card();
    card.boot(&card.insert(Some("10000000abcdef01"), &[PORT_A]))
        .await;
    // A new network card, then a serial number a firmware update rewrote.
    let new_port = card.insert(Some("10000000abcdef01"), &[PORT_B]);
    assert_eq!(card.boot(&new_port).await, Outcome::Same);
    let new_serial = card.insert(Some("rewritten-serial"), &[PORT_B]);
    assert_eq!(card.boot(&new_serial).await, Outcome::Same);
    assert!(card.is_untouched());
}

#[tokio::test]
async fn without_a_serial_number_the_built_in_port_decides() {
    let card = card();
    card.boot(&card.insert(None, &[PORT_A])).await;
    // An address that was set, or made up, is not the port's own.
    let pinned = card.insert(None, &[]);
    add_port(&pinned, "eth0", "02:c6:75:83:1a:3e", "3");
    add_port(&pinned, "eth1", "02:c6:75:83:1a:3f", "0");
    assert_eq!(card.boot(&pinned).await, Outcome::Unknown);
    assert!(card.is_untouched());
    let other = card.insert(None, &[PORT_B]);
    assert!(matches!(card.boot(&other).await, Outcome::Reset { .. }));
}

#[tokio::test(start_paused = true)]
async fn a_port_that_comes_up_late_is_waited_for() {
    let card = card();
    card.boot(&card.insert(None, &[PORT_A])).await;
    let sources = card.insert(None, &[PORT_B]);
    let late = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        add_port(&sources, "eth1", PORT_A, "0");
    };
    let check = check_at(&card.files, &sources, PORT_PATIENCE, &card.machine);
    let (outcome, ()) = tokio::join!(check, late);
    assert_eq!(outcome, Outcome::Same);
    assert!(card.is_untouched());
}

#[tokio::test]
async fn a_node_without_a_device_id_has_none_to_defend() {
    let card = card();
    std::fs::remove_file(&card.files.device_id).unwrap();
    let home = card.insert(Some("10000000abcdef01"), &[]);
    assert_eq!(card.boot(&home).await, Outcome::Unknown);
    assert!(!card.files.hardware.exists());
}
