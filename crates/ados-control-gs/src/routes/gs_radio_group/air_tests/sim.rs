//! The simulated air, station and drone.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ados_groundlink::groups::{GroupBoard, Heard};
use ados_link_model::hop::caps::CapsExchange;
use ados_link_model::hop::{build_ground_beacon, derive_pair_key, parse_presence_beacon, HopState};
use ados_protocol::radio_groups::GroupState;
use ados_protocol::shutdown::Shutdown;
use ados_radio::daemon::hop_supervisor::{
    emit_presence_beacons_on, serve_moves, ControlPlane, HopRadio, MoveContext,
};
use ados_radio::radio_cmd::{HopVerdict, MoveRequest};
use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep, Instant};

use super::*;

const DRONE: &str = "drone-0002";
pub(super) const SLOT: u8 = 2;
pub(super) const G1: u8 = 149;
pub(super) const G2: u8 = 153;
/// Unix time when a simulation starts.
const EPOCH_S: f64 = 1_800_000_000.0;

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct World {
    began: Instant,
    /// `None` while the receive plane is down.
    board: Option<Arc<GroupBoard>>,
    /// The groups' run-dir file.
    file: Option<RadioGroupsDoc>,
    heard: Option<Heard>,
    /// The control service runs.
    control: bool,
    g2_channel: u8,
    /// Nothing crosses the air.
    silent: bool,
    /// The station's beacons on this channel are lost.
    pub(super) deaf_on: Option<u8>,
    /// The channel the drone's radio is on; `None` while it is off.
    channel: Option<u8>,
    state: Arc<tokio::sync::Mutex<HopState>>,
    requests: Option<mpsc::Sender<MoveRequest>>,
    /// What the drone's radio left for its control service, and what that saved.
    left: Option<u8>,
    saved: Option<u8>,
}

pub(super) type Shared = Arc<Mutex<World>>;

impl World {
    fn unix(&self) -> f64 {
        EPOCH_S + self.began.elapsed().as_secs_f64()
    }
}

struct SimRadio(Shared);

#[async_trait]
impl ControlPlane for SimRadio {
    type Port = ();
    fn iface(&self) -> &str {
        "sim0"
    }
    async fn bind_return_port(&self) -> std::io::Result<()> {
        Ok(())
    }
    async fn recv_return(&self, _: &(), _: &mut [u8]) -> std::io::Result<usize> {
        std::future::pending().await
    }
    async fn send_control(&self, pkt: &[u8]) {
        let said = parse_presence_beacon(pkt, &derive_pair_key(None)).expect("a beacon");
        let mut w = lock(&self.0);
        let (Some(on), Some(board), false) = (w.channel, w.board.clone(), w.silent) else {
            return;
        };
        let groups = board.doc().groups;
        let listens = |id: &str| board.slots(id).contains(&SLOT);
        if groups.iter().any(|g| g.channel == on && listens(&g.id)) {
            w.heard = Some(Heard {
                channel: said.channel,
                at_unix: w.unix(),
            });
        }
    }
    async fn live_channel(&self) -> Option<u8> {
        lock(&self.0).channel
    }
}

#[async_trait]
impl HopRadio for SimRadio {
    async fn set_channel(&self, channel: u8) -> bool {
        lock(&self.0).channel = Some(channel);
        true
    }
    async fn respawn_group(&self) -> bool {
        true
    }
    async fn pick_hop_target(&self, current: u8, _: Option<&BTreeSet<u8>>) -> u8 {
        current
    }
    async fn restore_monitor_if_needed(&self, _: u8) {}
    fn bind_active(&self) -> bool {
        false
    }
    fn paired(&self) -> bool {
        true
    }
    fn write_sidecar(&self, _: &str, value: &Value) {
        lock(&self.0).left = value["channel"].as_u64().map(|c| c as u8);
    }
}

/// How the request to the drone fares.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Ask {
    Answered,
    RequestLost,
    AnswerLost,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Fault {
    None,
    ControlRestarts,
    PlaneRestarts,
    StationPowerCut,
    DroneRadioRestarts,
    DronePowerCut,
    AirLost,
}

pub(super) struct Sim {
    pub(super) w: Shared,
    pub(super) registry: PathBuf,
    drone: Mutex<Vec<JoinHandle<()>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    _dir: tempfile::TempDir,
}

impl Drop for Sim {
    fn drop(&mut self) {
        for t in lock(&self.tasks).iter().chain(lock(&self.drone).iter()) {
            t.abort();
        }
    }
}

/// The station's side as one move sees it.
pub(super) struct SimStation {
    w: Shared,
    registry: PathBuf,
    ask: Ask,
}

impl SimStation {
    fn board(&self) -> Option<Arc<GroupBoard>> {
        lock(&self.w).board.clone()
    }
}

impl Station for SimStation {
    async fn command(&self, cmd: GroundlinkCommand) -> Result<(), String> {
        let board = self.board().ok_or("not running")?;
        match cmd {
            GroundlinkCommand::GroupMoveBegin { slot, to } => board
                .begin_move(slot.unwrap(), &to.unwrap())
                .map_err(|e| e.0),
            GroundlinkCommand::GroupMoveTold {
                slot,
                settles_at_ms,
            } => board
                .told_move(slot.unwrap(), settles_at_ms.unwrap())
                .then_some(())
                .ok_or_else(String::new),
            GroundlinkCommand::GroupMoveEnd { slot } => {
                board.end_move(slot.unwrap());
                Ok(())
            }
            other => panic!("{other:?}"),
        }
    }

    async fn groups(&self) -> Option<RadioGroupsDoc> {
        let w = lock(&self.w);
        w.file.clone().filter(|_| w.board.is_some())
    }

    /// The drone's own route gives its radio five seconds to answer.
    async fn ask(&self, body: Value) -> Asked {
        let requests = lock(&self.w).requests.clone();
        let (Some(requests), false) = (requests, self.ask == Ask::RequestLost) else {
            sleep(ASK_TIMEOUT).await;
            return Asked::Silent;
        };
        let (reply, verdict) = oneshot::channel();
        let request = MoveRequest {
            channel: body["channel"].as_u64().unwrap() as u8,
            asked_at: Instant::now(),
            reply,
        };
        if requests.try_send(request).is_err() {
            return Asked::Refused("busy".into());
        }
        let verdict = tokio::time::timeout(Duration::from_secs(5), verdict).await;
        if self.ask == Ask::AnswerLost {
            sleep(ASK_TIMEOUT).await;
            return Asked::Silent;
        }
        match verdict {
            Ok(Ok(HopVerdict::Accepted { .. })) => Asked::Going,
            Ok(Ok(HopVerdict::Rejected { reason })) => Asked::Refused(reason.into()),
            Ok(Err(_)) | Err(_) => Asked::Silent,
        }
    }

    async fn keep(&self, group: &str) -> bool {
        keep_group(&self.registry, DRONE, group)
    }

    async fn kept(&self) -> Option<String> {
        group_of(&self.registry)
    }

    fn now_ms(&self) -> u64 {
        (lock(&self.w).unix() * 1000.0) as u64
    }
}

pub(super) fn group_of(registry: &Path) -> Option<String> {
    let fleet = FleetRegistry::load(registry);
    let slot = fleet.slots().find(|s| s.device_id == DRONE)?;
    Some(slot.group_id().to_owned())
}

impl Sim {
    /// A drone that settled on `group`, whose channel is `drone_on`.
    pub(super) fn new(group: &str, drone_on: u8, g2_channel: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let registry = dir.path().join("fleet.json");
        let mut fleet = FleetRegistry::default();
        // The first slot is one the first group always hears.
        fleet.allocate("drone-0001").unwrap();
        assert_eq!(fleet.allocate(DRONE), Some(SLOT));
        fleet.set_group(DRONE, group);
        fleet.persist(&registry).unwrap();
        let w = Arc::new(Mutex::new(World {
            began: Instant::now(),
            board: None,
            file: None,
            heard: None,
            control: true,
            g2_channel,
            silent: false,
            deaf_on: None,
            channel: None,
            state: Arc::new(tokio::sync::Mutex::new(HopState::new(drone_on))),
            requests: None,
            left: None,
            saved: Some(drone_on).filter(|c| *c != G1),
        }));
        let sim = Self {
            w,
            registry,
            drone: Mutex::default(),
            tasks: Mutex::default(),
            _dir: dir,
        };
        sim.start_plane();
        sim.start_drone();
        let mut tasks = lock(&sim.tasks);
        tasks.push(tokio::spawn(plane(sim.w.clone())));
        tasks.push(tokio::spawn(services(sim.w.clone(), sim.registry.clone())));
        drop(tasks);
        sim
    }

    fn start_plane(&self) {
        let board = Arc::new(GroupBoard::new(5602, self.registry.clone()));
        let mut w = lock(&self.w);
        board.set_running(&[("g1".into(), G1), ("g2".into(), w.g2_channel)]);
        board.refresh_registry();
        if let Some(before) = &w.file {
            board.resume_moves(before);
        }
        w.heard = None;
        w.board = Some(board);
    }

    fn stop_drone(&self) {
        for t in lock(&self.drone).drain(..) {
            t.abort();
        }
        let mut w = lock(&self.w);
        (w.channel, w.requests) = (None, None);
    }

    /// The drone's radio service comes up on the channel it finds.
    fn start_drone(&self) {
        let mut w = lock(&self.w);
        let home = w.left.or(w.saved).unwrap_or(G1);
        let state = Arc::new(tokio::sync::Mutex::new(HopState::new(home)));
        let (tx, rx) = mpsc::channel(1);
        (w.channel, w.state, w.requests) = (Some(home), state.clone(), Some(tx));
        drop(w);
        let ctx = MoveContext {
            pair_key: derive_pair_key(None),
            pairing_channel: G1,
            device_id: DRONE.into(),
            enabled_channels: Arc::default(),
            operating_channel: Arc::new(AtomicU64::new(home.into())),
            state,
            caps: Arc::<CapsExchange>::default(),
        };
        let (moves, beacons) = (SimRadio(self.w.clone()), SimRadio(self.w.clone()));
        lock(&self.drone).extend([
            tokio::spawn(async move { serve_moves(&moves, ctx, rx, Shutdown::new()).await }),
            tokio::spawn(async move {
                let key = derive_pair_key(None);
                emit_presence_beacons_on(&beacons, DRONE, home, &key, Shutdown::new()).await;
            }),
        ]);
    }

    pub(super) fn station(&self, ask: Ask) -> SimStation {
        SimStation {
            w: self.w.clone(),
            registry: self.registry.clone(),
            ask,
        }
    }

    pub(super) async fn strike(&self, fault: Fault, the_move: &JoinHandle<MoveResult>) {
        let secs = |s| sleep(Duration::from_secs(s));
        match fault {
            Fault::None => {}
            Fault::ControlRestarts => {
                the_move.abort();
                lock(&self.w).control = false;
                secs(3).await;
                lock(&self.w).control = true;
            }
            Fault::PlaneRestarts => {
                lock(&self.w).board = None;
                secs(3).await;
                self.start_plane();
            }
            Fault::StationPowerCut => {
                the_move.abort();
                {
                    let mut w = lock(&self.w);
                    (w.board, w.file, w.control) = (None, None, false);
                }
                secs(30).await;
                self.start_plane();
                lock(&self.w).control = true;
            }
            Fault::DroneRadioRestarts => {
                self.stop_drone();
                secs(3).await;
                self.start_drone();
            }
            Fault::DronePowerCut => {
                self.stop_drone();
                lock(&self.w).left = None;
                secs(20).await;
                self.start_drone();
            }
            Fault::AirLost => {
                lock(&self.w).silent = true;
                secs(15).await;
                lock(&self.w).silent = false;
            }
        }
    }

    /// The moment the drone makes `channel` its home, before the station can have
    /// heard of it. At the latest after 20 s.
    pub(super) async fn drone_settles_on(&self, channel: u8) {
        for _ in 0..2_000 {
            let state = lock(&self.w).state.clone();
            if state.lock().await.home_channel == channel {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// Both sides agree where the drone is, and it was heard there just now.
    pub(super) async fn settled_on(&self) -> Result<u8, String> {
        let state = lock(&self.w).state.clone();
        let home = state.lock().await.home_channel;
        let w = lock(&self.w);
        let group = group_of(&self.registry).unwrap();
        let served = if group == "g1" { G1 } else { w.g2_channel };
        let heard = w.heard.map(|h| (h.channel, w.unix() - h.at_unix));
        if w.channel == Some(served)
            && home == served
            && heard.is_some_and(|(on, ago)| on == served && ago < 15.0)
        {
            return Ok(served);
        }
        Err(format!(
            "registered on {served}, the drone is on {:?} with home {home}, last heard {heard:?}",
            w.channel
        ))
    }
}

/// The receive plane: its supervisor's step, its groups' transmitters and the
/// station's beacons.
async fn plane(w: Shared) {
    let key = derive_pair_key(None);
    let mut epochs = 100u64;
    let mut step = 0u64;
    loop {
        sleep(Duration::from_millis(250)).await;
        step += 1;
        let Some(board) = lock(&w).board.clone() else {
            continue;
        };
        if step.is_multiple_of(4) {
            board.refresh_registry();
        }
        let heard = lock(&w).heard;
        board.step_moves(
            |id| heard.filter(|_| id == DRONE),
            Instant::now().into_std(),
        );
        let doc = board.doc();
        for group in &doc.groups {
            let lane = board.lane(&group.id);
            let slots = board.slots(&group.id);
            if slots.is_empty() {
                lane.set_state(GroupState::Idle, None);
                continue;
            }
            lane.set_state(GroupState::Up, None);
            epochs += 1;
            lane.set_transmitting(Some(epochs));
            let sought = board.sought_on(&group.id);
            lane.set_listening(slots.into_iter().filter(|s| !sought.contains(s)).collect());
        }
        let mut say = board.arrivals();
        if step.is_multiple_of(40) {
            say.extend(board.beacons());
        }
        let up = |channel| {
            let groups = &doc.groups;
            let on = groups.iter().find(|g| g.channel == channel);
            on.is_some_and(|g| !board.slots(&g.id).is_empty())
        };
        let (on, state) = {
            let mut now = lock(&w);
            now.file = Some(doc.clone());
            let on = now
                .channel
                .filter(|c| !now.silent && now.deaf_on != Some(*c));
            (on, now.state.clone())
        };
        for (_, channel) in say.into_iter().filter(|(_, c)| on == Some(*c) && up(*c)) {
            let frame = build_ground_beacon("gs-0001", channel, true, 1, &key);
            let peer = parse_presence_beacon(&frame, &key).unwrap();
            state.lock().await.on_peer_beacon(peer);
        }
    }
}

/// The two control services' keepers.
async fn services(w: Shared, registry: PathBuf) {
    loop {
        sleep(SETTLE_EVERY).await;
        let mut now = lock(&w);
        if now.channel.is_some() && now.left.is_some() {
            now.saved = now.left.take();
        }
        let running = now.control && now.board.is_some();
        if let Some(file) = now.file.as_ref().filter(|_| running) {
            keep_arrivals(&registry, file);
        }
    }
}
