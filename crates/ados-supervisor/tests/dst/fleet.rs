//! Several drones bound to one ground station in turn: the station gives each
//! the keypair it already holds, so the drones before it stay on the air.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ados_link_model::config::FleetIdentity;
use ados_link_model::roles::ADOS_SWARMBUS_UNIT;
use ados_supervisor::bind::keys;
use ados_supervisor::bind::orchestrator::BindOrchestrator;
use ados_supervisor::bind::{BindRole, UPSTREAM_DRONE_KEY, UPSTREAM_GS_KEY};

use crate::check;
use crate::host::{boot_handles, SimPm};
use crate::sim::quiet_emitter;
use crate::world::{key_blob, key_origin, lock, rig, Faults, File, Shared, World, DRONE, GS};

/// One ground station and whichever drone is next to it.
struct Bench {
    w: Shared,
    gs: BindOrchestrator,
    pm: Arc<SimPm>,
}

impl Bench {
    /// Must be called on the paused runtime.
    fn new(events: ados_protocol::logd::emitter::EventEmitter) -> Self {
        let w: Shared = Arc::new(Mutex::new(World::new(1, Faults::clean())));
        lock(&w).rigs[GS]
            .units
            .insert(ADOS_SWARMBUS_UNIT.to_string(), true);
        let (host, pm) = boot_handles(&w, GS);
        let gs = BindOrchestrator::with_host(host, pm.clone(), events);
        Self { w, gs, pm }
    }

    fn file(&self, path: &str) -> Option<Vec<u8>> {
        lock(&self.w).rigs[GS]
            .files
            .get(path)
            .map(|f| f.data.clone())
    }

    fn put(&self, path: &str, data: Vec<u8>) {
        let mut g = lock(&self.w);
        let mtime = g.wall_now();
        g.rigs[GS]
            .files
            .insert(path.to_string(), File { data, mtime });
    }

    fn radio_key(&self) -> Option<Vec<u8>> {
        self.file(BindRole::Gs.key_path())
    }

    /// Bind the station alone: no drone has a window open.
    async fn bind_alone(&self, rekey: bool) -> serde_json::Value {
        self.gs
            .start_local_bind(
                BindRole::Gs,
                None,
                "operator",
                None,
                rekey,
                std::future::pending(),
            )
            .await
            .expect("no other bind runs")
    }

    /// Bind a freshly flashed drone on `slot`; the key it ends with.
    async fn bind_new_drone(&self, slot: u8, rekey: bool) -> Vec<u8> {
        lock(&self.w).rigs[DRONE] = rig(BindRole::Drone, "drone");
        let (host, pm) = boot_handles(&self.w, DRONE);
        let drone = BindOrchestrator::with_host(host, pm, quiet());
        let fleet = FleetIdentity {
            fleet_id: 1,
            fleet_slot: slot,
        };
        let (ground, air) = tokio::join!(
            self.bind_alone(rekey),
            drone.start_local_bind(
                BindRole::Drone,
                None,
                "operator",
                Some(fleet),
                false,
                std::future::pending(),
            )
        );
        assert_eq!(ground["state"], "paired", "{ground}");
        assert_eq!(air.expect("no other bind runs")["state"], "paired");
        let g = lock(&self.w);
        g.rigs[DRONE].key().expect("the drone took a key").to_vec()
    }

    /// The trace lines written since byte `from` that name `unit`.
    fn unit_lines(&self, from: usize, unit: &str) -> Vec<String> {
        String::from_utf8_lossy(&lock(&self.w).trace.bytes[from..])
            .lines()
            .filter(|l| l.contains(unit))
            .map(str::to_string)
            .collect()
    }
}

/// An emitter for a drone that lives only as long as one bind.
fn quiet() -> ados_protocol::logd::emitter::EventEmitter {
    std::thread::spawn(quiet_emitter)
        .join()
        .expect("an emitter")
}

/// Run `body` on a paused clock.
fn on_bench<F: Future<Output = ()>>(body: impl FnOnce(Bench) -> F) {
    let events = quiet_emitter();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("a paused runtime")
        .block_on(async move { body(Bench::new(events)).await });
}

/// Whether `drone` still decodes and is decoded by the station's radio key.
fn on_the_air(drone: &[u8], ground: &[u8]) -> bool {
    matches!(
        (key_origin(drone), key_origin(ground)),
        (Some((a, 0)), Some((b, 1))) if a == b
    )
}

#[test]
fn dst_a_second_drone_gets_the_key_the_first_one_has() {
    on_bench(|b| async move {
        // A station that was never paired generates its key for the first drone.
        let first = b.bind_new_drone(1, false).await;
        let ground = b.radio_key().expect("the station took its half");
        assert!(on_the_air(&first, &ground));

        let second = b.bind_new_drone(2, false).await;
        assert_eq!(second, first, "one fleet, one key");
        assert_eq!(b.radio_key().as_ref(), Some(&ground));
        assert_eq!(lock(&b.w).keygens, 1);

        // A bind no drone answers leaves everything as it is.
        assert_eq!(b.bind_alone(false).await["state"], "failed");
        assert_eq!(b.radio_key().as_ref(), Some(&ground));
        assert_eq!(b.file(UPSTREAM_DRONE_KEY).as_ref(), Some(&first));

        // An unpaired station still has its fleet: the next bind restores it.
        lock(&b.w).rigs[GS].files.remove(BindRole::Gs.key_path());
        assert_eq!(b.bind_new_drone(3, false).await, first);
        assert_eq!(b.radio_key().as_ref(), Some(&ground));
    });
}

#[test]
fn dst_a_new_fleet_key_is_only_kept_once_a_drone_took_it() {
    on_bench(|b| async move {
        let first = b.bind_new_drone(1, false).await;
        let ground = b.radio_key().expect("the station took its half");

        assert_eq!(b.bind_alone(true).await["state"], "failed");
        assert_eq!(b.radio_key().as_ref(), Some(&ground));
        assert_eq!(b.file(UPSTREAM_DRONE_KEY).as_ref(), Some(&first));

        let second = b.bind_new_drone(2, true).await;
        let new_ground = b.radio_key().expect("the station took its half");
        assert!(on_the_air(&second, &new_ground));
        assert!(
            !on_the_air(&first, &new_ground),
            "the first drone is cut off"
        );
    });
}

#[test]
fn dst_a_station_without_the_drone_half_refuses_before_touching_its_radio() {
    on_bench(|b| async move {
        // A key installed from another station, beside an old pair of its own.
        b.put(BindRole::Gs.key_path(), key_blob(7, 1));
        b.put(UPSTREAM_GS_KEY, key_blob(3, 1));
        b.put(UPSTREAM_DRONE_KEY, key_blob(3, 0));
        let session = b.bind_alone(false).await;
        assert_eq!(session["state"], "failed");
        assert!(
            session["error"].as_str().unwrap_or("").contains("--rekey"),
            "{session}"
        );
        assert_eq!(b.radio_key(), Some(key_blob(7, 1)));
        assert_eq!(b.file(UPSTREAM_DRONE_KEY), Some(key_blob(3, 0)));
        let radio = b.unit_lines(0, BindRole::Gs.normal_unit());
        assert!(!radio.iter().any(|l| l.contains("stops")), "{radio:?}");

        // With the drone half beside it, a stale copy of the station's own half
        // does not matter.
        b.put(UPSTREAM_DRONE_KEY, key_blob(7, 0));
        assert_eq!(b.bind_new_drone(1, false).await, key_blob(7, 0));
        assert_eq!(b.radio_key(), Some(key_blob(7, 1)));
    });
}

#[test]
fn dst_applying_the_key_a_running_station_has_restarts_nothing() {
    on_bench(|b| async move {
        let _ = b.bind_new_drone(1, false).await;
        let ground = b.radio_key().expect("the station took its half");
        let (host, _) = boot_handles(&b.w, GS);
        let from = lock(&b.w).trace.bytes.len();
        let apply = |key: Vec<u8>| {
            let (pm, host) = (b.pm.clone(), host.clone());
            async move {
                keys::apply_keypair(pm, host, &key, BindRole::Gs, None, None, None)
                    .await
                    .expect("applied")
            }
        };
        apply(ground).await;
        let radio = b.unit_lines(from, BindRole::Gs.normal_unit());
        assert!(!radio.iter().any(|l| l.contains("stops")), "{radio:?}");
        assert!(b.unit_lines(from, ADOS_SWARMBUS_UNIT).is_empty());
        assert!(b.unit_lines(from, "writes").is_empty());

        // Another key has to reach every process that reads it.
        apply(key_blob(9, 1)).await;
        let radio = b.unit_lines(from, BindRole::Gs.normal_unit());
        assert!(radio.iter().any(|l| l.contains("stops")), "{radio:?}");
        assert!(!b.unit_lines(from, ADOS_SWARMBUS_UNIT).is_empty());
    });
}

#[test]
fn dst_a_key_handed_over_the_hotspot_ends_like_a_bind() {
    on_bench(|b| async move {
        let key = b.bind_new_drone(1, false).await;
        lock(&b.w).rigs[DRONE] = rig(BindRole::Drone, "drone");
        let (host, pm) = boot_handles(&b.w, DRONE);
        let drone = BindOrchestrator::with_host(host, pm, quiet());
        let fleet = FleetIdentity {
            fleet_id: 7,
            fleet_slot: 2,
        };
        // An unpaired drone is looking for a ground station over the radio when
        // the key arrives.
        let looking = drone.start_local_bind(
            BindRole::Drone,
            None,
            "auto",
            None,
            false,
            std::future::pending(),
        );
        let handed = async {
            tokio::time::sleep(Duration::from_secs(20)).await;
            while drone
                .install_fleet_key(&key, "ground-0001", fleet, Some(153))
                .await
                .is_err()
            {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        };
        let (session, ()) = tokio::join!(looking, handed);
        assert_eq!(session.expect("no other bind runs")["state"], "aborted");
        {
            let g = lock(&b.w);
            assert!(g.radio_link(), "the drone is on the station's key");
            let cfg = check::radio_config(&g.rigs[DRONE]).expect("a radio config");
            assert_eq!((cfg.fleet_id, cfg.fleet_slot), (7, 2));
            assert_eq!(cfg.rendezvous_channel(), 153);
            assert_eq!(cfg.paired_with_device_id.as_deref(), Some("ground-0001"));
            assert!(!check::armed(&g.rigs[DRONE]), "auto-pair is disarmed");
        }

        // Handed the same key again, it is left alone.
        let from = lock(&b.w).trace.bytes.len();
        drone
            .install_fleet_key(&key, "ground-0001", fleet, Some(153))
            .await
            .expect("nothing to do");
        assert_eq!(lock(&b.w).trace.bytes.len(), from);
        // Nor does an answer without a channel move it, or one with the same.
        assert!(drone.holds_fleet_key(&key, fleet, None));
        assert!(!drone.holds_fleet_key(&key, fleet, Some(161)));
    });
}

/// A station that made its key by itself, and that key.
async fn self_keyed(b: &Bench) -> Vec<u8> {
    assert_eq!(b.gs.create_fleet_key().await, Ok(true));
    b.radio_key().expect("the station's half")
}

#[test]
fn dst_a_station_with_no_key_makes_one_and_no_second() {
    on_bench(|b| async move {
        let ground = self_keyed(&b).await;
        let shared = b.file(UPSTREAM_DRONE_KEY).expect("the drones' half");
        assert!(on_the_air(&shared, &ground));
        assert!(b.gs.awaits_drone(), "nobody has it yet");
        assert!(!b.gs.session_active());
        {
            let g = lock(&b.w);
            assert!(g.rigs[GS].unit_running(BindRole::Gs.normal_unit()));
            assert!(!g.rigs[GS].setup_complete, "the setup portal stays");
            assert!(check::armed_or_unset(&g.rigs[GS]), "auto-pair stays armed");
        }
        assert_eq!(b.gs.create_fleet_key().await, Ok(false));
        assert_eq!(b.radio_key().as_ref(), Some(&ground));

        // The first bind hands that key out, and the station is paired.
        assert_eq!(b.bind_new_drone(1, false).await, shared);
        assert_eq!(b.radio_key(), Some(ground));
        assert!(!b.gs.awaits_drone());
        assert_eq!(lock(&b.w).keygens, 1);
    });
}

#[test]
fn dst_a_station_never_makes_a_key_beside_one_that_is_there() {
    let radio = BindRole::Gs.key_path();
    let whole = vec![
        (radio, key_blob(7, 1)),
        (UPSTREAM_GS_KEY, key_blob(7, 1)),
        (UPSTREAM_DRONE_KEY, key_blob(7, 0)),
    ];
    let cases = [
        // A key from another station, without its drone half.
        vec![(radio, key_blob(7, 1))],
        // Halves that do not belong together, one alone, one cut short.
        vec![
            (UPSTREAM_GS_KEY, key_blob(3, 1)),
            (UPSTREAM_DRONE_KEY, key_blob(4, 0)),
        ],
        vec![(UPSTREAM_DRONE_KEY, key_blob(3, 0))],
        vec![(radio, vec![1u8; 10])],
        // Unpaired by the operator: the fleet's pair is kept for the next bind.
        whole[1..].to_vec(),
        whole,
    ];
    for files in cases {
        on_bench(|b| async move {
            for (path, data) in &files {
                b.put(path, data.clone());
            }
            let before = lock(&b.w).rigs[GS].files.clone();
            assert_eq!(b.gs.create_fleet_key().await, Ok(false));
            assert_eq!(lock(&b.w).rigs[GS].files, before);
            assert_eq!(lock(&b.w).keygens, 0);
            assert!(!b.gs.awaits_drone());
        });
    }
}

#[test]
fn dst_a_bind_that_starts_while_the_key_is_made_uses_that_key() {
    // Either may take the guard first; the other one must fit in.
    for key_first in [true, false] {
        on_bench(|b| async move {
            let creating = async {
                if !key_first {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                b.gs.create_fleet_key().await
            };
            let binding = async {
                if key_first {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                b.bind_new_drone(1, false).await
            };
            let (created, drone) = tokio::join!(creating, binding);
            assert_eq!(created, Ok(key_first));
            assert!(on_the_air(&drone, &b.radio_key().expect("a radio key")));
            assert_eq!(lock(&b.w).keygens, 1, "one key, whoever made it");
            assert!(!b.gs.awaits_drone());
        });
    }
}

#[test]
fn dst_a_key_cut_off_half_made_is_made_again_after_the_restart() {
    on_bench(|b| async move {
        // The previous process died between its key generator and the install.
        b.put(UPSTREAM_GS_KEY, key_blob(5, 1));
        b.put(UPSTREAM_DRONE_KEY, key_blob(5, 0));
        b.put(
            ados_supervisor::bind::UPSTREAM_PAIR_BACKUP,
            br#"{"gs_key":null,"drone_key":null}"#.to_vec(),
        );
        b.gs.recover_interrupted().await;
        assert_eq!(b.file(UPSTREAM_DRONE_KEY), None);
        let _ = self_keyed(&b).await;
        assert!(b.gs.awaits_drone());
    });
}

#[test]
fn dst_a_failed_first_bind_leaves_the_station_waiting_on_its_key() {
    on_bench(|b| async move {
        let ground = self_keyed(&b).await;
        assert_eq!(b.bind_alone(false).await["state"], "failed");
        assert_eq!(b.radio_key(), Some(ground));
        assert!(b.gs.awaits_drone());
    });
}

#[test]
fn dst_the_search_ends_with_the_first_drone_and_pauses_after_a_contact() {
    use ados_supervisor::auto_pair::first_drone::{FirstDrone, LISTEN_AFTER_CONTACT};
    on_bench(|b| async move {
        let mut first = FirstDrone::default();
        assert!(!first.searching(&b.gs, || false), "it holds no key");
        first.make_key(&b.gs).await;
        assert!(first.searching(&b.gs, || false));
        assert!(first.may_look());

        // Nobody answered: look again at once.
        first.after_bind(&serde_json::json!({"state": "failed", "last_frame_at_s": null}));
        assert!(first.may_look());
        // A drone answered and may have the key: listen for it first.
        first.after_bind(&serde_json::json!({"state": "failed", "last_frame_at_s": 4.2}));
        assert!(!first.may_look());
        tokio::time::sleep(LISTEN_AFTER_CONTACT).await;
        assert!(first.may_look());

        assert!(!first.searching(&b.gs, || true), "it is heard");
        assert!(!first.searching(&b.gs, || false), "and stays found");
    });
}
