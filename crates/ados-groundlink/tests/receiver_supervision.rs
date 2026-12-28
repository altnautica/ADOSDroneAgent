#![cfg(unix)]

//! The receivers of a two-drone ground station, with shell scripts standing in
//! for `wfb_rx`: a dead one is respawned alone, and the shown drone's receiver is the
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
use ados_groundlink::groups::{GroupBoard, GroupLane};
use ados_groundlink::watchdog::RxProcess;
use ados_groundlink::wfb_rx::receivers::RESPAWN_SPACING;
use ados_groundlink::wfb_rx::{
    FleetReceivers, GroundRadio, GsAdapterInfo, GsRegSnapshot, IfaceBringUp, Program, ServedDrone,
    SharedRxHealth, SharedValidCounter, SlotLinks, SlotSet, StatsContext, SystemClock,
    WfbRxManager,
};
use ados_groundlink::AuxCounters;
use ados_link_model::config::{link_id, RadioAdaptersConfig, WfbConfig};
use ados_protocol::logd::emitter::IngestEmitter;
use ados_radio::adapter::{resolve_roles, AdapterPlan, DetectedAdapter, DetectionOutcome};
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
    fn detect<'a>(
        &'a self,
        _pin: &'a str,
        _in_use: &'a [DetectedAdapter],
    ) -> BoxFuture<'a, DetectionOutcome> {
        Box::pin(async { Default::default() })
    }
    fn present(&self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async { Vec::new() })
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
        shown: true,
    }
}

/// A station that runs `groups`, as seen by `id`.
fn lane(groups: &[&str], id: &str) -> GroupLane {
    let board = Arc::new(GroupBoard::new(5602, RUN_DIR.path().join("no-fleet.json")));
    let running: Vec<(String, u8)> = groups.iter().map(|g| ((*g).to_owned(), 149)).collect();
    board.set_running(&running);
    board.lane(id)
}

/// The slots of the registered drones 1 to `n`.
fn drones(n: u8) -> SlotSet {
    SlotSet {
        slots: (1..=n).collect(),
        registered: (1..=n).collect(),
        sought: BTreeSet::new(),
    }
}

fn context(served: ServedDrone) -> Arc<StatsContext> {
    context_in(lane(&["g1"], "g1"), served)
}

fn context_in(lane: GroupLane, served: ServedDrone) -> Arc<StatsContext> {
    Arc::new(StatsContext {
        lane,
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
                (slot, "aux", rx.aux_pid()),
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
    let mut fleet = FleetReceivers::start(&manager, ctx.clone(), 1, &drones(2), start).unwrap();
    fleet.tick(drone(1), start).await;
    let before = pids(&fleet);

    // Drone 2's aux receiver dies; the next tick starts another one.
    let first = fleet.slot(2).unwrap().aux_pid();
    kill(first);
    let up = start + RESPAWN_SPACING;
    tick_until(&mut fleet, up, |f| {
        let pid = f.slot(2).unwrap().aux_pid();
        pid.is_some() && pid != first
    })
    .await;
    for (was, is) in before.iter().zip(pids(&fleet)) {
        let respawned = (was.0, was.1) == (2, "aux");
        assert_eq!(*was != is, respawned, "{was:?} became {is:?}");
    }
    assert_eq!(ctx.child_restarts.load(Ordering::SeqCst), 1);

    // One that dies again right after its start waits out the spacing.
    kill(fleet.slot(2).unwrap().aux_pid());
    tick_until(&mut fleet, up, |f| f.slot(2).unwrap().aux_pid().is_none()).await;
    fleet
        .tick(drone(1), up + RESPAWN_SPACING - Duration::from_millis(1))
        .await;
    assert_eq!(fleet.slot(2).unwrap().aux_pid(), None);
    fleet.tick(drone(1), up + RESPAWN_SPACING).await;
    assert!(fleet.slot(2).unwrap().aux_pid().is_some());
}

#[tokio::test]
async fn the_generation_ends_only_when_the_primary_video_cannot_be_kept_up() {
    let manager = manager(SILENT);
    let start = Instant::now();
    let mut fleet =
        FleetReceivers::start(&manager, context(drone(1)), 1, &drones(2), start).unwrap();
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
async fn every_drone_s_video_is_received_and_the_shown_one_is_published() {
    let manager = manager(DECODING);
    let ctx = context(drone(1));
    let fleet_id = WfbConfig::default().fleet_id;
    let packets = |slot: u8| i64::from(link_id(fleet_id, slot));
    let mut set = drones(2);
    // Slot 3 is only listened on, for a drone that was just paired.
    set.slots.insert(3);
    let mut fleet = FleetReceivers::start(&manager, ctx.clone(), 1, &set, Instant::now()).unwrap();
    fleet.tick(drone(1), Instant::now()).await;
    assert!(fleet.slot(2).unwrap().video_pid().is_some());
    assert_eq!(fleet.slot(3).unwrap().video_pid(), None);
    assert_eq!(fleet.listening(), BTreeSet::from([1, 2, 3]));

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
        assert!(body.get("radio_groups").is_none(), "one group is no group");
        let now = Instant::now();
        assert_eq!(ctx.links.served(now).packets_received, packets(slot));
        // The feedback source holds the drone under its own slot.
        let measured = ctx.links.measured(now);
        assert!(measured
            .iter()
            .any(|(s, stats)| *s == slot && stats.packets_received == packets(slot)));
    }
}

/// Two radio groups in one process: what happens to one group's receivers is
/// invisible to the other's.
#[tokio::test]
async fn a_group_that_dies_leaves_the_other_s_receivers_and_counters_alone() {
    let board = lane(&["g1", "g2"], "g1").board().clone();
    let (dying, living) = (manager(SILENT), manager(DECODING));
    let start = Instant::now();
    let first = context_in(board.lane("g1"), drone(1));
    let other = ServedDrone {
        shown: false,
        ..drone(1)
    };
    let second = context_in(board.lane("g2"), other.clone());
    let mut g1 = FleetReceivers::start(&dying, first.clone(), 1, &drones(1), start).unwrap();
    let mut g2 = FleetReceivers::start(&living, second.clone(), 1, &drones(2), start).unwrap();
    g2.tick(other.clone(), start).await;
    let before = pids(&g2);

    let up = start + RESPAWN_SPACING;
    let primary = g1.primary_rx();
    let killed = g1.slot(1).unwrap().video_pid();
    kill(killed);
    tick_until(&mut g1, up, |f| {
        let pid = f.slot(1).unwrap().video_pid();
        pid.is_some() && pid != killed
    })
    .await;
    kill(g1.slot(1).unwrap().video_pid());
    tick_until(&mut g1, up, |_| !primary.is_running()).await;
    drop(g1);

    let give_up = Instant::now() + Duration::from_secs(10);
    let heard = second.counter.get();
    while second.counter.get() == heard {
        assert!(Instant::now() < give_up, "the other group went quiet");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    g2.tick(other, up).await;
    assert_eq!(pids(&g2), before);
    assert!(g2.primary_rx().is_running());
    assert_eq!(second.child_restarts.load(Ordering::SeqCst), 0);
    assert_eq!(first.child_restarts.load(Ordering::SeqCst), 1);
    assert_eq!(first.counter.get(), 0);
}

#[tokio::test]
async fn a_moved_primary_leaves_the_drones_that_stay_undisturbed() {
    let manager = manager(SILENT);
    let start = Instant::now();
    let gone = SlotSet {
        slots: BTreeSet::from([2]),
        registered: BTreeSet::from([2]),
        sought: BTreeSet::new(),
    };
    let beside = context_in(lane(&["g1", "g2"], "g2"), drone(1));
    let mut fleet = FleetReceivers::start(&manager, beside, 1, &drones(2), start).unwrap();
    fleet.tick(drone(1), start).await;
    let before = pids(&fleet);
    assert!(fleet.follow(&gone, start));
    assert_eq!(pids(&fleet), before);
    assert!(!fleet.follow(&SlotSet::default(), start), "nobody is left");

    // Alone, a released primary takes a new generation, as it always did.
    let mut alone =
        FleetReceivers::start(&manager, context(drone(1)), 1, &drones(2), start).unwrap();
    assert!(!alone.follow(&gone, start));
}

#[tokio::test]
async fn a_drone_that_is_only_looked_for_costs_one_receiver_until_it_is_ours() {
    let manager = manager(SILENT);
    let start = Instant::now();
    let beside = context_in(lane(&["g1", "g2"], "g1"), drone(1));
    let mut set = drones(1);
    set.slots.insert(2);
    set.sought.insert(2);
    let mut fleet = FleetReceivers::start(&manager, beside, 1, &set, start).unwrap();
    fleet.tick(drone(1), start).await;
    let slot = fleet.slot(2).unwrap();
    assert!(slot.control.pid().is_some());
    assert_eq!((slot.aux_pid(), slot.video_pid()), (None, None));
    assert_eq!(fleet.listening(), BTreeSet::from([1]));

    // Found here: it gets the rest, and its control receiver never stopped.
    let control = slot.control.pid();
    assert!(fleet.follow(&drones(2), start));
    fleet.tick(drone(1), start).await;
    let slot = fleet.slot(2).unwrap();
    assert!(slot.aux_pid().is_some() && slot.video_pid().is_some());
    assert_eq!(slot.control.pid(), control);
}
