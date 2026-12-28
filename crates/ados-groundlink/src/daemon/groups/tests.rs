use std::pin::Pin;

use ados_protocol::radio_groups::GroupState;
use ados_radio::backend::BackendKind;
use futures_util::FutureExt;

use super::*;
use crate::acquire::ChannelSetter;
use crate::wfb_rx::{IfaceBringUp, KernelRadio, Program};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn adapter(usb: &str) -> DetectedAdapter {
    DetectedAdapter {
        ifname: usb.into(),
        mac: None,
        usb_path: Some(usb.into()),
        driver: "rtl88x2eu".into(),
        chipset: "RTL8812EU".into(),
        verified: true,
        usb_speed_mbps: Some(480),
        usb_degraded: false,
    }
}

/// The adapters plugged in, and which of them a detection put to the proof.
#[derive(Default)]
struct Plugged {
    adapters: std::sync::Mutex<Vec<String>>,
    probed: std::sync::Mutex<Vec<String>>,
    /// One that fails its check.
    failing: std::sync::Mutex<Option<String>>,
}

impl Plugged {
    fn with(paths: &[&str]) -> Arc<Self> {
        let plugged = Arc::new(Self::default());
        plugged.set(paths);
        plugged
    }

    fn set(&self, paths: &[&str]) {
        *self.adapters.lock().unwrap() = paths.iter().map(|p| (*p).to_owned()).collect();
    }

    fn take_probed(&self) -> Vec<String> {
        std::mem::take(&mut *self.probed.lock().unwrap())
    }
}

struct FakeRadio(Arc<Plugged>);

impl GroundRadio for FakeRadio {
    fn kind(&self) -> BackendKind {
        BackendKind::KernelMonitor
    }
    fn detect<'a>(
        &'a self,
        _: &'a str,
        in_use: &'a [DetectedAdapter],
    ) -> BoxFuture<'a, DetectionOutcome> {
        let plugged = self.0.adapters.lock().unwrap().clone();
        self.0.probed.lock().unwrap().extend(
            plugged
                .iter()
                .filter(|p| !in_use.iter().any(|a| a.ifname == **p))
                .cloned(),
        );
        let failing = self.0.failing.lock().unwrap().clone();
        Box::pin(async move {
            let found = plugged.iter().map(|p| DetectedAdapter {
                verified: failing.as_ref() != Some(p),
                ..adapter(p)
            });
            DetectionOutcome {
                scanned: Vec::new(),
                candidates: found.collect(),
            }
        })
    }
    fn present(&self) -> BoxFuture<'_, Vec<String>> {
        let plugged = self.0.adapters.lock().unwrap().clone();
        Box::pin(async move { plugged })
    }
    fn channel_sets<'a>(&'a self, _: &'a str) -> BoxFuture<'a, (BTreeSet<u8>, BTreeSet<u8>)> {
        Box::pin(async { Default::default() })
    }
    fn bring_up_iface<'a>(&'a self, _: &'a str, _: IfaceBringUp) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn setter(&self) -> Arc<dyn ChannelSetter> {
        KernelRadio.setter()
    }
    fn rx_program(&self) -> Program {
        KernelRadio.rx_program()
    }
    fn tx_program(&self) -> Program {
        KernelRadio.tx_program()
    }
    fn release<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

struct Bench {
    board: Arc<GroupBoard>,
    desk: AdapterDesk,
    plugged: Arc<Plugged>,
    _dir: tempfile::TempDir,
}

impl Bench {
    fn new(paths: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let board = Arc::new(GroupBoard::new(5602, dir.path().join("fleet.json")));
        board.set_running(&[(FIRST_GROUP.to_owned(), 149)]);
        Self {
            desk: AdapterDesk::new(
                board.clone(),
                dir.path().join("config.yaml"),
                dir.path().join("channels.json"),
                157,
            ),
            board,
            plugged: Plugged::with(paths),
            _dir: dir,
        }
    }

    async fn resolve(&self, group: &str) -> Vec<String> {
        let radio = FakeRadio(self.plugged.clone());
        match self.desk.resolve(&self.board.lane(group), &radio, "").await {
            Resolution::Ready(plan) => plan.radio_ifaces(),
            _ => Vec::new(),
        }
    }

    async fn scan(&self, times: usize) {
        let radio = FakeRadio(self.plugged.clone());
        let mut seen = BTreeMap::new();
        for _ in 0..times {
            self.desk.scan(&radio, "", &mut seen).await;
        }
    }

    fn dirty(&self, group: &str) -> bool {
        self.board
            .lane(group)
            .until_dirty()
            .now_or_never()
            .is_some()
    }
}

const FOUR: [&str; 4] = ["1-1.1", "1-1.2", "2-1.1", "2-1.2"];

#[tokio::test]
async fn each_group_gets_its_own_adapters_and_never_probes_another_s() {
    let bench = Bench::new(&FOUR);
    let g1 = bench.resolve("g1").await;
    assert_eq!(g1.len(), 2);
    assert!(bench.board.several());
    bench.plugged.take_probed();
    let g2 = bench.resolve("g2").await;
    assert_eq!(g2.len(), 2);
    assert!(g1.iter().all(|a| !g2.contains(a)));
    let probed = bench.plugged.take_probed();
    assert!(
        g1.iter().all(|a| !probed.contains(a)),
        "the first group's adapters are in use: {probed:?}"
    );
    assert!(!bench.dirty("g1") && !bench.dirty("g2"));
}

#[tokio::test]
async fn a_lost_adapter_starts_its_own_group_over_and_no_other() {
    let bench = Bench::new(&FOUR);
    let g1 = bench.resolve("g1").await;
    let g2 = bench.resolve("g2").await;
    let left: Vec<&str> = FOUR.into_iter().filter(|a| *a != g2[0]).collect();
    bench.plugged.set(&left);
    bench.scan(1).await;
    assert!(!bench.dirty("g2"), "it may only have reset");
    bench.scan(2).await;
    assert!(bench.dirty("g2") && !bench.dirty("g1"));

    // The adapter that is left takes over the transmitting.
    assert_eq!(bench.resolve("g2").await, [g2[1].clone()]);
    let doc = bench.board.doc();
    assert_eq!(doc.group("g2").unwrap().adapters[0].role, "rxtx");
    assert_eq!(doc.group("g1").unwrap().adapters.len(), g1.len());
    assert!(!bench.dirty("g1"));
}

#[tokio::test]
async fn adapters_plugged_in_later_start_a_second_group() {
    let bench = Bench::new(&FOUR[..2]);
    assert_eq!(bench.resolve("g1").await.len(), 2);
    bench.board.lane("g1").set_state(GroupState::Up, None);
    assert!(!bench.board.several());

    bench.plugged.set(&FOUR[..3]);
    bench.scan(3).await;
    assert!(!bench.board.several(), "three are one group");
    assert!(!bench.dirty("g1"));

    bench.plugged.set(&FOUR);
    bench.scan(3).await;
    assert!(bench.board.several());
    assert!(bench.dirty("g1"), "it now has a channel to keep to");
    assert_eq!(bench.resolve("g1").await.len(), 2);
    assert_eq!(bench.resolve("g2").await.len(), 2);
}

/// An adapter that is plugged back in is often not ready when it first shows up.
#[tokio::test]
async fn an_adapter_that_fails_its_first_check_is_tried_again() {
    let bench = Bench::new(&FOUR);
    bench.resolve("g1").await;
    let g2 = bench.resolve("g2").await;
    let left: Vec<&str> = FOUR.into_iter().filter(|a| *a != g2[1]).collect();
    bench.plugged.set(&left);
    bench.scan(3).await;
    assert_eq!(bench.resolve("g2").await, [g2[0].clone()]);

    bench.plugged.set(&FOUR);
    *bench.plugged.failing.lock().unwrap() = Some(g2[1].clone());
    bench.scan(3).await;
    assert!(!bench.dirty("g2"));
    *bench.plugged.failing.lock().unwrap() = None;
    bench.scan(3).await;
    assert!(bench.dirty("g2"));
    assert_eq!(bench.resolve("g2").await.len(), 2);
}

/// The first group's first run already keeps to the channel the groups gave it.
#[tokio::test]
async fn the_groups_decide_how_a_group_runs_before_it_starts() {
    let bench = Bench::new(&FOUR);
    let station = WfbConfig::default();
    let radio = Arc::new(FakeRadio(bench.plugged.clone()));
    let mut backend =
        wfb_rx::DirectGroundBackend::new(station.clone(), RadioGroup::default(), radio);
    let lane = bench.board.lane("g1");
    backend.manager_mut().run_as(&station, &lane);
    bench.desk.resolve_for(&lane, &mut backend, &station).await;
    let channel = backend.manager().config().rendezvous_channel();
    assert_eq!(channel, 157, "the one the groups gave it");
    assert!(
        backend.manager().keeps_channel(),
        "it never looks elsewhere"
    );
}

/// Give `g2` channel `to` in the settings and start the station anew.
fn restarted_with_g2_on(bench: &Bench, to: u8) -> AdapterDesk {
    let dir = bench._dir.path();
    let config = dir.join("config.yaml");
    let groups =
        format!("radio:\n  groups:\n    - {{ id: g1 }}\n    - {{ id: g2, channel: {to} }}\n");
    std::fs::write(&config, groups).unwrap();
    AdapterDesk::new(bench.board.clone(), config, dir.join("channels.json"), 157)
}

#[tokio::test]
async fn a_group_stays_on_its_channel_until_its_drones_have_left() {
    let mut bench = Bench::new(&FOUR);
    let registry = bench._dir.path().join("fleet.json");
    let mut fleet = crate::fleet::FleetRegistry::default();
    fleet.allocate("drone-0001").unwrap();
    fleet.set_group("drone-0001", "g2");
    fleet.persist(&registry).unwrap();
    bench.resolve("g1").await;
    let on = |bench: &Bench| bench.board.doc().group("g2").unwrap().channel;
    assert_eq!(on(&bench), 153);

    bench.desk = restarted_with_g2_on(&bench, 161);
    bench.resolve("g1").await;
    assert_eq!(on(&bench), 153, "its drone is there");
    let notes = bench.desk.notes.lock().unwrap().clone();
    assert!(notes[0].contains("stays on channel 153"), "{notes:?}");

    fleet.set_group("drone-0001", "g1");
    fleet.persist(&registry).unwrap();
    bench.desk = restarted_with_g2_on(&bench, 161);
    bench.resolve("g1").await;
    assert_eq!(on(&bench), 161);
    assert!(bench.desk.notes.lock().unwrap().is_empty());
}

#[test]
fn a_channel_that_drones_are_on_is_not_given_to_another_group() {
    let dir = tempfile::tempdir().unwrap();
    let mut channels = channels::GroupChannels::load(dir.path().join("channels.json"));
    channels.running(&[("g1".into(), 149), ("g3".into(), 161)]);
    let group = |id: &str, channel| ados_link_model::config::RadioGroup {
        id: id.into(),
        channel,
    };
    let mut cfg = RadioAdaptersConfig {
        groups: vec![
            group("g1", None),
            group("g2", Some(161)),
            group("g3", Some(153)),
        ],
        ..Default::default()
    };
    channels.keep(&mut cfg, &BTreeSet::from(["g3".to_owned()]), 149);
    let on: Vec<(String, u8)> = cfg
        .groups(149)
        .into_iter()
        .map(|g| (g.id, g.channel))
        .collect();
    assert_eq!(on, [("g1".to_owned(), 149), ("g3".to_owned(), 161)]);
    assert_eq!(channels.notes.len(), 2, "both groups say why");
}
