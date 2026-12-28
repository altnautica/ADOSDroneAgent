//! Listening to the drones while somebody listens to the station.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ados_control_core::routes::ws::KEEPALIVE_FRAME;
use ados_control_core::state::AppState;
use ados_fleet_link::{Dial, Socket};
use ados_groundlink::FleetSlot;
use ados_protocol::framebus::VISION_DETECTION_VERSION;
use futures_util::StreamExt;
use parking_lot::Mutex;
use serde::de::IgnoredAny;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Message;

use super::lease::{end_radio_boxes, DetectionLease};
use super::{radio, DetectionHub, Via};
use crate::routes::gs_fleet_members::actions::lane_to;
use crate::routes::gs_fleet_members::lane::{DroneHttp, LanPeer, Lane};
use crate::routes::gs_fleet_members::FleetControl;
use crate::routes::gs_fleet_slot::registered_slots;

/// How often the drones listened to are matched to the drones there are.
const MATCH_EVERY: Duration = Duration::from_secs(1);
/// The wait before a drone's stream is opened again.
const RECONNECT: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// A drone's stream beats every five seconds, so one silent this long is dead.
const SILENCE: Duration = Duration::from_secs(15);
/// How long the drones get to take their leases back when the last client
/// leaves. A lease nobody took back runs out by itself.
const RELEASE_WAIT: Duration = Duration::from_secs(4);

/// The largest message taken from a drone. Every one waits for the clients in a
/// queue of its own copies, so this bounds what a drone can make this process
/// hold; a batch of a hundred boxes is a tenth of it.
const MAX_MESSAGE: usize = 256 * 1024;
/// Read buffer per drone. A usual batch fits.
const READ_BUFFER: usize = 16 * 1024;

/// One drone to listen to and the way to it.
#[derive(Clone)]
pub struct Drone {
    pub slot: FleetSlot,
    pub lane: Lane,
}

/// What a lane depends on: a change of it starts the drone's task over.
#[derive(PartialEq, Eq)]
enum Way {
    /// And whether its leases go over the radio.
    Hotspot(LanPeer, bool),
    Radio(Option<String>),
}

impl Drone {
    fn way(&self) -> Way {
        match &self.lane {
            Lane::Lan(_, peer, _) => Way::Hotspot(peer.clone(), self.lane.writes_by_radio()),
            Lane::Radio(_, slot) => Way::Radio(slot.relay_secret.clone()),
        }
    }
}

/// Why a drone's task ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Keep listening.
    No,
    /// The drone is reached another way now, or is gone.
    Replaced,
    /// Nobody listens any more.
    Release,
}

/// Listen for as long as this process runs, over the fleet `control` watches.
pub async fn run(state: AppState, control: Arc<FleetControl>) {
    let fleet = {
        let control = Arc::clone(&control);
        move || {
            registered_slots()
                .into_iter()
                .filter_map(|slot| {
                    let lane = lane_to(&state, &control, &slot)?;
                    Some(Drone { slot, lane })
                })
                .collect()
        }
    };
    let socket = ados_protocol::paths::fleet_detections_sock();
    listen(control, fleet, socket).await;
}

/// [`run`] over the drones `fleet` names and the radio batches on `socket`.
pub(super) async fn listen(
    control: Arc<FleetControl>,
    fleet: impl Fn() -> Vec<Drone> + Send + Sync,
    socket: PathBuf,
) {
    let hub = &control.detections;
    let mut clients = hub.clients.subscribe();
    loop {
        if clients.wait_for(|n| *n > 0).await.is_err() {
            return;
        }
        let mut upstreams = Upstreams::default();
        let names = Mutex::new(HashMap::new());
        let name = |slot: u8| names.lock().get(&slot).cloned();
        let match_drones = async {
            let mut tick = tokio::time::interval(MATCH_EVERY);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let drones = fleet();
                *names.lock() = drones
                    .iter()
                    .map(|d| (d.slot.slot, d.slot.device_id.clone()))
                    .collect();
                upstreams.reconcile(drones, &control);
            }
        };
        tokio::select! {
            _ = clients.wait_for(|n| *n == 0) => {}
            _ = match_drones => {}
            _ = radio::forward(&socket, hub, name) => {}
        }
        upstreams.release().await;
        hub.sources.lock().clear();
    }
}

struct Upstream {
    way: Way,
    stop: watch::Sender<Stop>,
    task: JoinHandle<()>,
}

/// One task per drone listened to.
#[derive(Default)]
struct Upstreams {
    running: HashMap<String, Upstream>,
}

impl Upstreams {
    fn reconcile(&mut self, drones: Vec<Drone>, control: &Arc<FleetControl>) {
        let drones: HashMap<String, Drone> = drones
            .into_iter()
            .map(|d| (d.slot.device_id.clone(), d))
            .collect();
        self.running.retain(|id, upstream| {
            let keep = drones.get(id).is_some_and(|d| d.way() == upstream.way)
                && !upstream.task.is_finished();
            if !keep {
                upstream.stop.send_replace(Stop::Replaced);
            }
            keep
        });
        for (id, drone) in drones {
            self.running.entry(id).or_insert_with(|| {
                let (stop, stopped) = watch::channel(Stop::No);
                Upstream {
                    way: drone.way(),
                    stop,
                    task: tokio::spawn(watch_drone(drone, Arc::clone(control), stopped)),
                }
            });
        }
    }

    /// Give every lease back, before a client that comes next takes new ones.
    async fn release(self) {
        for upstream in self.running.values() {
            upstream.stop.send_replace(Stop::Release);
        }
        let deadline = Instant::now() + RELEASE_WAIT;
        for (_, mut upstream) in self.running {
            if tokio::time::timeout_at(deadline, &mut upstream.task)
                .await
                .is_err()
            {
                upstream.task.abort();
            }
        }
    }
}

async fn watch_drone(drone: Drone, control: Arc<FleetControl>, mut stop: watch::Receiver<Stop>) {
    let mut lease = DetectionLease::over(drone.lane.clone());
    let listening = async {
        match &drone.lane {
            // The batches come through the receive plane; the drone only has to
            // be asked for them.
            Lane::Radio(..) => lease.keep().await,
            Lane::Lan(http, peer, _) => {
                read_stream(&drone.lane, http, peer, &control, &mut lease).await
            }
        }
    };
    let why = tokio::select! {
        _ = listening => Stop::Replaced,
        why = stop.wait_for(|s| *s != Stop::No) => why.map_or(Stop::Replaced, |why| *why),
    };
    let id = &drone.slot.device_id;
    match &drone.lane {
        Lane::Lan(..) => control.detections.close(Via::Hotspot, |other| other == id),
        Lane::Radio(..) => control.detections.close(Via::Radio, |other| other == id),
    }
    // A drone that is reached another way gets its lease from that way's task.
    if why == Stop::Release {
        lease.release().await;
    }
}

/// Read the drone's own stream, opening it again whenever it ends.
async fn read_stream(
    lane: &Lane,
    http: &DroneHttp,
    peer: &LanPeer,
    control: &FleetControl,
    lease: &mut DetectionLease,
) {
    let hub = &control.detections;
    let link = peer.link();
    let dial = Dial {
        path: "/api/vision/detections/ws",
        max_message: MAX_MESSAGE,
        read_buffer: READ_BUFFER,
        prepare: |tcp| tcp.set_nodelay(true),
        timeout: CONNECT_TIMEOUT,
    };
    loop {
        match http.station().dial(&link, dial).await {
            Ok(mut stream) => {
                tokio::select! {
                    _ = read_batches(&mut stream, hub, &peer.device_id) => {}
                    _ = async {
                        end_radio_boxes(lane).await;
                        lease.keep().await
                    } => {}
                }
                hub.close(Via::Hotspot, |id| id == peer.device_id);
            }
            Err(error) => {
                tracing::debug!(device_id = %peer.device_id, %error, "fleet_detections_refused");
            }
        }
        tokio::time::sleep(RECONNECT).await;
    }
}

/// What a batch has to have to be handed on. The rest is the client's to read.
#[derive(serde::Deserialize)]
struct Batch {
    v: u16,
    #[serde(rename = "detections")]
    _detections: Vec<IgnoredAny>,
}

fn is_batch(text: &str) -> bool {
    serde_json::from_str::<Batch>(text).is_ok_and(|b| b.v == VISION_DETECTION_VERSION)
}

/// Hand on every batch until the stream ends or goes silent. A drone whose
/// vision is off closes the stream before its first frame, so only a frame says
/// that its boxes are being heard.
async fn read_batches(stream: &mut Socket, hub: &DetectionHub, device_id: &str) {
    let mut told = false;
    while let Ok(Some(Ok(message))) = timeout(SILENCE, stream.next()).await {
        let Message::Text(text) = message else {
            continue;
        };
        if text.as_str() == KEEPALIVE_FRAME {
            hub.open(device_id);
        } else if is_batch(&text) {
            hub.open(device_id);
            hub.batch(device_id, Via::Hotspot, &text);
        } else if !std::mem::replace(&mut told, true) {
            tracing::warn!(device_id, "fleet_detections_not_a_batch");
        }
    }
}
