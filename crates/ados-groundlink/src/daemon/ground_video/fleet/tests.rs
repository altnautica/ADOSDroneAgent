use std::net::Ipv4Addr;

use super::*;

mod fake;
use fake::{Behaviour, Drones, LogText, MediaServer};

/// A deadline no healthy step comes near.
const GIVE_UP: Duration = Duration::from_secs(20);

/// The paths in the media server's own file, which the bridge must not touch.
const FOREIGN: [&str; 2] = ["cam", "d02-low"];

/// A bridge, the server it configures, the drones it asks and its registry.
struct Bench {
    dir: tempfile::TempDir,
    registry: FleetRegistry,
    server: MediaServer,
    drones: Drones,
    bridge: Bridge,
}

impl Bench {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key = ApiKey::new("first-start");
        key.store(&dir.path().join("api.key")).unwrap();
        let server = MediaServer::start(&key, &FOREIGN).await;
        let drones = Drones::start().await;
        let bridge = Bridge::new(
            FleetVideo {
                registry: dir.path().join("fleet.json"),
                selection: dir.path().join("fleet-selection.json"),
                run_dir: dir.path().to_path_buf(),
                api_key: dir.path().join("api.key"),
                api_port: server.port,
                drone_port: drones.port,
                timing: Timing {
                    every: Duration::from_millis(20),
                    ask_again: Duration::from_millis(20),
                    recheck: Duration::from_millis(50),
                    away_after: Duration::from_millis(400),
                },
            },
            Ingests::default(),
        );
        Self {
            dir,
            registry: FleetRegistry::default(),
            server,
            drones,
            bridge,
        }
    }

    /// Register a drone, or change the link of one that is. Returns its slot.
    fn link(&mut self, device_id: &str, api_key: &str) -> u8 {
        let slot = self.registry.allocate(device_id).unwrap();
        self.registry.entry_mut(device_id).unwrap().lan = Some(LanLink {
            addr: Ipv4Addr::LOCALHOST,
            api_key: api_key.to_string(),
        });
        self.persist();
        slot
    }

    fn persist(&self) {
        let path = self.dir.path().join("fleet.json");
        self.registry.persist(&path).unwrap();
    }

    /// Run passes until `done` holds.
    async fn until(&mut self, what: &str, done: impl Fn(&MediaServer) -> bool) {
        let deadline = Instant::now() + GIVE_UP;
        while !done(&self.server) {
            assert!(Instant::now() < deadline, "never happened: {what}");
            self.bridge.pass().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn until_listed(&mut self, name: &str) {
        self.until(name, |server| server.config(name).is_some())
            .await;
    }
}

fn source(api_key: &str, stream: &str) -> String {
    let password = RtspReadKey::derive(api_key);
    format!(
        "rtsp://viewer:{}@127.0.0.1:8554/{stream}",
        password.secret()
    )
}

#[tokio::test]
async fn each_linked_drone_gets_an_always_on_and_an_on_demand_path() {
    let mut bench = Bench::new().await;
    bench.drones.set("key-1", Behaviour::Dual(true));
    bench.drones.set("key-2", Behaviour::Dual(false));
    bench.link("drone-0001", "key-1");
    bench.link("drone-0002", "key-2");
    // Paired over the radio alone: it has no address to pull from.
    bench.registry.allocate("drone-0003").unwrap();
    bench.persist();
    bench.until_listed("d01-grid").await;
    bench.until_listed("d02-grid").await;

    let expected = |api_key, stream, on_demand| {
        Some(serde_json::json!({
            "source": source(api_key, stream),
            "rtspTransport": "tcp",
            "sourceOnDemand": on_demand,
            "sourceOnDemandStartTimeout": "8s",
            "sourceOnDemandCloseAfter": "10s",
        }))
    };
    let server = &bench.server;
    assert_eq!(server.config("d01-grid"), expected("key-1", "grid", false));
    assert_eq!(server.config("d01-main"), expected("key-1", "main", true));
    // One encoder: its only stream is also the always-on one.
    assert_eq!(server.config("d02-grid"), expected("key-2", "main", false));
    assert_eq!(server.config("d02-main"), expected("key-2", "main", true));
    assert_eq!(
        server.names(),
        [
            "cam", "d01-grid", "d01-main", "d01-rtl", "d02-grid", "d02-low", "d02-main", "d02-rtl",
            "d03-rtl"
        ]
    );

    // Every registered drone may send over the radio, with a hotspot link or
    // without one; this box publishes what is heard.
    for name in ["d01-rtl", "d03-rtl"] {
        assert_eq!(server.config(name).unwrap()["source"], "publisher");
    }

    // Nothing changed, so nothing more is asked of the server.
    server.take_asked();
    bench.bridge.pass().await;
    assert!(bench.server.take_asked().is_empty());
}

#[tokio::test]
async fn a_changed_link_changes_the_paths_in_place() {
    let mut bench = Bench::new().await;
    bench.drones.set("old-key", Behaviour::Dual(true));
    bench.link("drone-0001", "old-key");
    bench.until_listed("d01-grid").await;
    bench.server.take_asked();

    // Before the drone answers at its new link, what it said still holds.
    bench.link("drone-0001", "new-key");
    bench.bridge.pass().await;
    assert_eq!(
        bench.server.take_asked(),
        ["patch d01-grid", "patch d01-main"]
    );
    let config = bench.server.config("d01-grid").unwrap();
    assert_eq!(config["source"], source("new-key", "grid"));

    // The new address of a drone that moved goes the same way.
    let link = &mut bench.registry.entry_mut("drone-0001").unwrap().lan;
    link.as_mut().unwrap().addr = Ipv4Addr::new(192, 168, 4, 21);
    bench.persist();
    bench.bridge.pass().await;
    assert_eq!(
        bench.server.take_asked(),
        ["patch d01-grid", "patch d01-main"]
    );
    let config = bench.server.config("d01-main").unwrap();
    let source = config["source"].as_str().unwrap();
    assert!(source.ends_with("@192.168.4.21:8554/main"));
}

#[tokio::test]
async fn a_removed_drone_takes_its_paths_and_no_others_with_it() {
    let mut bench = Bench::new().await;
    for (id, key) in [("drone-0001", "key-1"), ("drone-0002", "key-2")] {
        bench.drones.set(key, Behaviour::Dual(true));
        bench.link(id, key);
    }
    bench.until_listed("d01-grid").await;
    bench.until_listed("d02-grid").await;
    bench.server.take_asked();

    assert!(bench.registry.release("drone-0002"));
    bench.persist();
    bench.bridge.pass().await;
    assert_eq!(
        bench.server.take_asked(),
        ["delete d02-grid", "delete d02-main", "delete d02-rtl"]
    );
    assert_eq!(
        bench.server.names(),
        ["cam", "d01-grid", "d01-main", "d01-rtl", "d02-low"]
    );
}

#[tokio::test]
async fn a_restarted_server_gets_every_path_back_in_one_pass() {
    let mut bench = Bench::new().await;
    bench.drones.set("key-1", Behaviour::Dual(true));
    bench.link("drone-0001", "key-1");
    bench.until_listed("d01-grid").await;
    let before = bench.server.names();

    // While it is down there is no key to call it with.
    let key_file = bench.dir.path().join("api.key");
    std::fs::remove_file(&key_file).unwrap();
    bench.server.take_asked();
    bench.bridge.pass().await;
    assert!(bench.server.take_asked().is_empty());

    let key = ApiKey::new("second-start");
    bench.server.restart(&key, &FOREIGN);
    key.store(&key_file).unwrap();
    bench.bridge.pass().await;
    assert_eq!(bench.server.names(), before);
    assert_eq!(
        bench.server.take_asked(),
        ["add d01-grid", "add d01-main", "add d01-rtl"]
    );
}

#[tokio::test]
async fn neither_a_silent_drone_nor_a_hung_call_holds_up_the_others() {
    let mut bench = Bench::new().await;
    bench.drones.set("key-1", Behaviour::Silent);
    bench.drones.set("key-2", Behaviour::Dual(true));
    bench.drones.set("key-3", Behaviour::Dual(true));
    bench.link("drone-0001", "key-1");
    bench.link("drone-0002", "key-2");
    bench.server.hang(Some("d02-main"));

    bench.until_listed("d02-grid").await;
    assert!(bench.server.config("d02-main").is_none());
    // Which stream to pull is not known yet, so nothing is guessed.
    assert!(bench.server.config("d01-grid").is_none());
    assert!(bench.server.config("d01-main").is_some());

    // The call is still hung, and a drone that joins now is served all the same.
    bench.link("drone-0003", "key-3");
    bench.until_listed("d03-grid").await;
    assert!(bench.server.config("d02-main").is_none());

    bench.server.hang(None);
    bench.until_listed("d02-main").await;
}

#[tokio::test]
async fn a_drone_that_left_is_not_pulled_until_it_answers_again() {
    let mut bench = Bench::new().await;
    bench.drones.set("key-1", Behaviour::Dual(true));
    bench.link("drone-0001", "key-1");
    bench.until_listed("d01-grid").await;

    // Its API is gone but its video runs: the stream is left alone.
    bench.server.set_ready("d01-grid", true);
    bench.drones.set("key-1", Behaviour::Silent);
    let past_away = Instant::now() + bench.bridge.video.timing.away_after * 2;
    while Instant::now() < past_away {
        bench.bridge.pass().await;
        assert!(bench.server.config("d01-grid").is_some());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    bench.server.set_ready("d01-grid", false);
    bench
        .until("the grid path goes", |server| {
            server.config("d01-grid").is_none()
        })
        .await;
    assert!(bench.server.config("d01-main").is_some());

    // It comes back with one encoder.
    bench.drones.set("key-1", Behaviour::Dual(false));
    bench.until_listed("d01-grid").await;
    let config = bench.server.config("d01-grid").unwrap();
    assert_eq!(config["source"], source("key-1", "main"));
}

#[tokio::test]
async fn no_key_or_password_reaches_the_log() {
    let (log, _collecting) = LogText::start();
    let mut bench = Bench::new().await;
    bench.drones.set("secret-key-1", Behaviour::Dual(true));
    bench.link("drone-0001", "secret-key-1");
    // This one's address is held by one that lacks its key, and the server
    // refuses its path.
    bench.link("drone-0002", "secret-key-2");
    bench.server.refuse(Some("d02-main"));
    bench.until_listed("d01-grid").await;
    let deadline = Instant::now() + GIVE_UP;
    while !log.text().contains("fleet_link_answer_not_from_the_drone") {
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let text = log.text();
    for event in ["fleet_video_path_set", "fleet_video_path_change_failed"] {
        assert!(text.contains(event), "{event} in {text}");
    }
    assert_eq!(text.matches("path_change_failed").count(), 1);
    for api_key in ["secret-key-1", "secret-key-2"] {
        assert!(!text.contains(api_key));
        assert!(!text.contains(RtspReadKey::derive(api_key).secret()));
    }
    assert!(!text.contains("first-start"));
}

#[tokio::test]
async fn the_station_shows_the_selected_drone_from_the_link_that_carries_it() {
    let mut bench = Bench::new().await;
    bench.registry.allocate("drone-0001").unwrap();
    bench.drones.set("key-2", Behaviour::Dual(true));
    bench.link("drone-0002", "key-2");
    let shows = |server: &MediaServer| server.config("main").map(|c| c["source"].clone());
    let path = |name: &str| Some(serde_json::json!(format!("rtsp://127.0.0.1:8554/{name}")));

    // Nobody chose: the lowest slot, which has only its radio, once that has
    // video.
    bench.until_listed("d02-grid").await;
    assert_eq!(shows(&bench.server), None);
    for path in ["d01-rtl", "d02-grid", "d02-rtl"] {
        bench.server.set_ready(path, true);
    }
    bench.bridge.pass().await;
    assert_eq!(shows(&bench.server), path("d01-rtl"));

    // A drone on the hotspot can be chosen like any other.
    let chosen = bench.bridge.video.selection.clone();
    ados_link_model::selection::store(&chosen, Some("drone-0002")).unwrap();
    bench.bridge.pass().await;
    assert_eq!(shows(&bench.server), path("d02-grid"));

    // The fleet table says that it went over to the radio.
    let table = |grid_path: &str| {
        serde_json::json!({"hotspots": [], "radio_groups": [], "reserved": [], "selected": null, "v": 1,
            "summary": {"drones": 1, "focus_max": 4, "focus_used": 0, "offline": 0, "rtl": 1,
                        "wifi": 0},
            "members": [{"ap_id": null, "armed": null, "bearer": "rtl", "detections_hz": null,
                "device_id": "drone-0002", "focus": false, "group": null, "last_seen_ms": null,
                "moving": false, "name": "", "retry_pct": null, "rx_mbps": null, "signal_dbm": null, "slot": 2,
                "system_id": null, "system_id_conflict": false, "tier": "low",
                "tier_pinned": false, "via_router": false, "video": {"grid_kbps": null, "grid_path": grid_path,
                "last_frame_age_ms": null, "main_kbps": null, "main_path": grid_path}}]})
    };
    let sidecar = bench.dir.path().join("fleet-members.json");
    std::fs::write(&sidecar, table("d02-rtl").to_string()).unwrap();
    bench.bridge.pass().await;
    assert_eq!(shows(&bench.server), path("d02-rtl"));
    // So the hotspot is spared its always-on stream until it is back, and full
    // quality can still be asked for.
    assert!(bench.server.config("d02-grid").is_none());
    assert!(bench.server.config("d02-main").is_some());
    // With no table the picture stays, rather than jump to a guess.
    std::fs::remove_file(&sidecar).unwrap();
    bench.bridge.pass().await;
    assert_eq!(shows(&bench.server), path("d02-rtl"));
    assert!(bench.server.config("d02-grid").is_some());

    // Its video stops, and so does the station's picture.
    bench.server.set_ready("d02-rtl", false);
    bench.bridge.pass().await;
    assert_eq!(shows(&bench.server), None);

    // The chosen drone leaves, and then the last one does.
    bench.registry.release("drone-0002");
    bench.persist();
    bench.bridge.pass().await;
    assert_eq!(shows(&bench.server), path("d01-rtl"));
    bench.registry.release("drone-0001");
    bench.persist();
    bench.bridge.pass().await;
    assert_eq!(shows(&bench.server), None);
}
