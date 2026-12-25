#![cfg(unix)]

//! The receivers of a two-drone ground station, with shell scripts standing in
//! for `wfb_rx`: a dead one is respawned alone, and the hero's receiver is the
//! one whose link is published and reported back.
//!
//! The run directory comes from the process environment, so these tests live in
//! a binary of their own.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use ados_groundlink::acquire::ChannelSetter;
use ados_groundlink::adapter_plan::Resolution;
use ados_groundlink::fanout::FanoutCounters;
use ados_groundlink::watchdog::RxProcess;
use ados_groundlink::wfb_rx::receivers::RESPAWN_SPACING;
use ados_groundlink::wfb_rx::{
    FleetReceivers, GroundRadio, GsAdapterInfo, GsRegSnapshot, IfaceBringUp, Program, ServedDrone,
    SharedRxHealth, SharedValidCounter, SlotLinks, StatsContext, SystemClock, WfbRxManager,
};
use ados_groundlink::AuxCounters;
use ados_link_model::config::{link_id, RadioAdaptersConfig, WfbConfig};
use ados_protocol::logd::emitter::IngestEmitter;
use ados_radio::adapter::{resolve_roles, AdapterPlan, DetectedAdapter};
use ados_radio::backend::BackendKind;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A receiver that runs and prints nothing.
const SILENT: &[&str] = &["-c", "exec sleep 600", "rx"];
/// A receiver that decodes as many packets a second as its link id, the fourth
/// argument (`-p <port> -i <link id>`), so every drone has its own reading.
const DECODING: &[&str] = &[
    "-c",
    "while :; do printf '1\\tPKT\\t%s:0:0:0:%s:%s:0:0:0:%s:1000\\n' \"$4\" \"$4\" \"$4\" \"$4\"; sleep 0.1; done",
    "rx",
];

/// The run directory of this test process.
static RUN_DIR: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("ADOS_RUN_DIR", dir.path());
    std::env::set_var("ADOS_WFB_KEY_DIR", dir.path());
    dir
});

struct ScriptRadio(&'static [&'static str]);

struct NoRetune;

impl ChannelSetter for NoRetune {
    fn set_channel<'a>(&'a self, _iface: &'a str, _channel: u8) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

impl GroundRadio for ScriptRadio {
    fn kind(&self) -> BackendKind {
        BackendKind::KernelMonitor
    }
    fn resolve<'a>(&'a self, _pin: &'a str, _mesh: bool) -> BoxFuture<'a, Resolution> {
        Box::pin(async { Resolution::NoAdapter })
    }
    fn channel_sets<'a>(&'a self, _iface: &'a str) -> BoxFuture<'a, (BTreeSet<u8>, BTreeSet<u8>)> {
        Box::pin(async { Default::default() })
    }
    fn bring_up_iface<'a>(&'a self, _iface: &'a str, _step: IfaceBringUp) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn setter(&self) -> Arc<dyn ChannelSetter> {
        Arc::new(NoRetune)
    }
    fn rx_program(&self) -> Program {
        Program {
            bin: "sh",
            lead: self.0,
        }
    }
    fn tx_program(&self) -> Program {
        self.rx_program()
    }
    fn release<'a>(&'a self, _iface: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn plan() -> AdapterPlan {
    let adapter = DetectedAdapter {
        ifname: "wlan1".into(),
        mac: None,
        usb_path: None,
        driver: "rtl88x2eu".into(),
        chipset: "RTL8812EU".into(),
        verified: true,
        usb_speed_mbps: Some(480),
        usb_degraded: false,
    };
    AdapterPlan::new(resolve_roles(
        &[adapter],
        &RadioAdaptersConfig::default(),
        false,
    ))
    .unwrap()
}

fn manager(script: &'static [&'static str]) -> WfbRxManager {
    LazyLock::force(&RUN_DIR);
    let mut manager = WfbRxManager::with_radio(WfbConfig::default(), Arc::new(ScriptRadio(script)));
    manager.set_plan(&plan());
    manager
}

fn drone(slot: u8) -> ServedDrone {
    ServedDrone {
        slot,
        device_id: Some(format!("drone-{slot}")),
    }
}

fn context(served: ServedDrone) -> Arc<StatsContext> {
    Arc::new(StatsContext {
        counter: SharedValidCounter::new(),
        links: SlotLinks::new(served),
        clock: Arc::new(SystemClock::default()),
        interface: "wlan1".into(),
        radio: Arc::new(NoRetune),
        channel: 149,
        rendezvous: 149,
        reg: GsRegSnapshot::default(),
        cfg: WfbConfig::default(),
        adapter: GsAdapterInfo::default(),
        plan: plan(),
        health: SharedRxHealth::new(),
        zombie_kills: Arc::new(AtomicU32::new(0)),
        child_restarts: Arc::new(AtomicU32::new(0)),
        ingest: IngestEmitter::with_socket("test", RUN_DIR.path().join("no-logd.sock")),
        fanout: FanoutCounters::new(),
        aux: AuxCounters::new(),
    })
}

fn kill(pid: Option<u32>) {
    let status = std::process::Command::new("kill")
        .args(["-9", &pid.expect("a running receiver").to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

/// Tick with drone 1 served, as of `now`, until `done`.
async fn tick_until(
    fleet: &mut FleetReceivers<'_>,
    now: Instant,
    done: impl Fn(&FleetReceivers<'_>) -> bool,
) {
    let give_up = Instant::now() + Duration::from_secs(10);
    loop {
        fleet.tick(drone(1), now).await;
        if done(fleet) {
            return;
        }
        assert!(Instant::now() < give_up, "the receivers never got there");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Every running process as `(slot, lane, pid)`.
fn pids(fleet: &FleetReceivers<'_>) -> Vec<(u8, &'static str, Option<u32>)> {
    [1, 2]
        .into_iter()
        .flat_map(|slot| {
            let rx = fleet.slot(slot).unwrap();
            [
                (slot, "video", rx.video_pid()),
                (slot, "aux", rx.aux.pid()),
                (slot, "control", rx.control.pid()),
            ]
        })
        .collect()
}

#[tokio::test]
async fn a_killed_receiver_is_respawned_alone() {
    let manager = manager(SILENT);
    let ctx = context(drone(1));
    let start = Instant::now();
    let mut fleet = FleetReceivers::start(&manager, ctx.clone(), 1, &[2], start).unwrap();
    let before = pids(&fleet);

    // Drone 2's aux receiver dies; the next tick starts another one.
    let first = fleet.slot(2).unwrap().aux.pid();
    kill(first);
    let up = start + RESPAWN_SPACING;
    tick_until(&mut fleet, up, |f| {
        let pid = f.slot(2).unwrap().aux.pid();
        pid.is_some() && pid != first
    })
    .await;
    for (was, is) in before.iter().zip(pids(&fleet)) {
        let respawned = (was.0, was.1) == (2, "aux");
        assert_eq!(*was != is, respawned, "{was:?} became {is:?}");
    }
    assert_eq!(ctx.child_restarts.load(Ordering::SeqCst), 1);

    // One that dies again right after its start waits out the spacing.
    kill(fleet.slot(2).unwrap().aux.pid());
    tick_until(&mut fleet, up, |f| f.slot(2).unwrap().aux.pid().is_none()).await;
    fleet
        .tick(drone(1), up + RESPAWN_SPACING - Duration::from_millis(1))
        .await;
    assert_eq!(fleet.slot(2).unwrap().aux.pid(), None);
    fleet.tick(drone(1), up + RESPAWN_SPACING).await;
    assert!(fleet.slot(2).unwrap().aux.pid().is_some());
}

#[tokio::test]
async fn the_generation_ends_only_when_the_primary_video_cannot_be_kept_up() {
    let manager = manager(SILENT);
    let start = Instant::now();
    let mut fleet = FleetReceivers::start(&manager, context(drone(1)), 1, &[2], start).unwrap();
    let primary = fleet.primary_rx();

    let first = fleet.slot(1).unwrap().video_pid();
    kill(first);
    let up = start + RESPAWN_SPACING;
    tick_until(&mut fleet, up, |f| {
        let pid = f.slot(1).unwrap().video_pid();
        pid.is_some() && pid != first
    })
    .await;
    assert!(primary.is_running(), "one death is repaired in place");

    // Dead again at once: the adapter is gone, not the process.
    kill(fleet.slot(1).unwrap().video_pid());
    tick_until(&mut fleet, up, |_| !primary.is_running()).await;
}

#[tokio::test]
async fn the_hero_slot_drives_the_published_link_and_the_feedback() {
    let manager = manager(DECODING);
    let ctx = context(drone(1));
    let fleet_id = WfbConfig::default().fleet_id;
    let packets = |slot: u8| i64::from(link_id(fleet_id, slot));
    let mut fleet = FleetReceivers::start(&manager, ctx.clone(), 1, &[2], Instant::now()).unwrap();
    // Nobody watches drone 2, so its video is not decoded.
    fleet.tick(drone(1), Instant::now()).await;
    assert_eq!(fleet.slot(2).unwrap().video_pid(), None);

    let sidecar = RUN_DIR.path().join("wfb-stats.json");
    let give_up = Instant::now() + Duration::from_secs(10);
    let published = |slot: u8| {
        let body = std::fs::read(&sidecar).ok()?;
        let body: serde_json::Value = serde_json::from_slice(&body).ok()?;
        (body["slot"] == slot && body["packets_received"] == packets(slot)).then_some(body)
    };
    for slot in [1, 2] {
        // The operator picks this drone.
        fleet.tick(drone(slot), Instant::now()).await;
        let body = loop {
            if let Some(body) = published(slot) {
                break body;
            }
            assert!(Instant::now() < give_up, "drone {slot} was never published");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(body["device_id"], format!("drone-{slot}"));
        assert_eq!(body["state"], "connected");
        let now = Instant::now();
        assert_eq!(ctx.links.served(now).packets_received, packets(slot));
        // The feedback source holds the hero under its own slot.
        let measured = ctx.links.measured(now);
        assert!(measured
            .iter()
            .any(|(s, stats)| *s == slot && stats.packets_received == packets(slot)));
    }

    // Back to drone 1: drone 2's video receiver stops with nobody watching.
    fleet.tick(drone(1), Instant::now()).await;
    assert_eq!(fleet.slot(2).unwrap().video_pid(), None);
    assert!(fleet.slot(1).unwrap().video_pid().is_some());
}
