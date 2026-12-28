//! MAVLink to and from the drones on the ground station's own hotspot.
//!
//! The radio's auxiliary lane is one shared channel: every drone hears every
//! uplink frame and keeps its own. The hotspot is the opposite, one link per
//! drone, so this module holds a WebSocket to each drone the fleet registry
//! gives an address for, publishes what they send where the radio's frames go
//! ([`crate::frame_ingest`]), and picks the link each uplink frame leaves on.
//! A client of this node's own MAVLink ports cannot tell which link a drone is
//! on, and nothing it does changes when a drone moves between them.
//!
//! What a drone sends comes over both links all the time and one copy is
//! published ([`Dedupe`]).
//!
//! ## Which drone an uplink frame goes to
//!
//! A drone is its device id, and here its fleet slot. A MAVLink system id is only
//! what a frame carries: autopilots leave the factory on the same one, so several
//! drones may use it at once, and each of them has its own link, its own
//! telemetry and its own operator all the same.
//!
//! It sits behind the same queue and standby gate as the radio
//! ([`crate::aux_uplink`]). Every frame comes with the drone its client named, if
//! it named one ([`crate::proxies`]):
//!
//! - **From a client that named a drone**, everything is for that drone alone.
//!   A frame that names a system id must name the one the drone uses now.
//! - **From a client that named none** (a third-party program on the merged
//!   stream), a frame that names a system id goes to the one drone that id can
//!   mean. While two drones use it, or did within the last minute, it can mean
//!   neither, and the frame is refused and counted.
//!   In the first seconds after a start, before every drone was heard, that is
//!   not known yet and it is refused as well. The fleet's only drone needs no
//!   such care: it takes every frame that does not name another id than its own.
//! - **HEARTBEAT, SYSTEM_TIME, TIMESYNC and GPS_RTCM_DATA** go to every link,
//!   whoever sent them. The radio carries them too, unless every drone is on the
//!   hotspot; it always carries the HEARTBEAT. A drone therefore hears its ground
//!   station on both links all the time, and one of them dropping never starts
//!   its lost-link action.
//! - **Anything else that names nobody**, from a client that named no drone (a
//!   command to target 0, a position input, a message this build does not know),
//!   goes to the fleet's only drone. With several it is refused and counted: it
//!   would act on all of them.
//!
//! A drone no link hears is still sent to, over the radio: the frame carries its
//! address, so nobody else takes it, and a Return must not wait for a downlink
//! that is weaker than the uplink.
//!
//! A drone's frames take the one link that carries it now, never both. Which one
//! is [`ados_link_model::link_choice`]'s rule: the radio after half a second of
//! silence on Wi-Fi, decided here on what these links hear, and back once the
//! `fleet-members` table says so. While that table is missing (its writer is
//! restarting) a drone stays on the link that works. On the radio they carry the
//! drone's [`DroneAddress`], so no other drone that hears them takes them.

mod address;
mod dedupe;
mod ids;
mod link;
mod queue;
mod registry;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ados_link_model::fleet_members::{Bearer as Carrier, FleetMembers};
use ados_link_model::pilot_target;
use ados_protocol::aux_mux::DroneAddress;
use ados_protocol::mavlink::Frames;
use ados_protocol::shutdown::Shutdown;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior};

use crate::connection::{locked, FcConnection};
use crate::frame_ingest::IngestCounters;
use crate::relayed::RelayedVehicles;

use address::{address, Address};
use link::{Endpoint, Link};

pub(crate) use address::{frame_target_system, is_fleet_wide, HEARTBEAT};
pub use dedupe::{Bearer, Dedupe};
pub use registry::{Lan, Member, FLEET_REGISTRY_PATH};

/// How often the registry is read again, the cadence every reader of it keeps.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(5);

/// How often every link is settled, so that a drone nothing is sent to changes
/// link too. A frame settles its own drone's link first.
const SETTLE_INTERVAL: Duration = Duration::from_millis(100);

/// How often the fleet table is read for the link it gives each drone.
const TABLE_INTERVAL: Duration = Duration::from_millis(500);

/// A drone's MAVLink WebSocket port.
const MAVLINK_WS_PORT: u16 = 8765;

/// Where the frames of a relayed drone go, whichever link they came over.
pub struct Ground {
    pub fc: Arc<FcConnection>,
    pub relayed: Arc<Mutex<RelayedVehicles>>,
    /// The hotspot links' own tally; the radio seam keeps another.
    pub counters: IngestCounters,
    /// Shared with the radio seam, so the second copy of a frame is dropped
    /// whichever link was slower.
    pub dedupe: Arc<Mutex<Dedupe>>,
}

/// A link and the task that keeps it up. Dropping it ends both.
struct Attached {
    link: Arc<Link>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.task.abort();
        self.link.queue.discard();
    }
}

/// One drone of the fleet.
struct Drone {
    member: Member,
    address: DroneAddress,
    /// Its link on the hotspot; `None` for one that has only the radio.
    wifi: Option<Attached>,
}

/// Frames for the radio, by the drone they are for. `None` is every drone.
pub(crate) type OnAir = Vec<(Option<DroneAddress>, Vec<u8>)>;

/// Add `frame` to what goes to `to`.
fn put(air: &mut OnAir, to: Option<DroneAddress>, frame: &[u8]) {
    match air.iter_mut().find(|(drone, _)| *drone == to) {
        Some((_, bytes)) => bytes.extend_from_slice(frame),
        None => air.push((to, frame.to_vec())),
    }
}

/// The only drone there is; `None` with several or none.
fn only(drones: &BTreeMap<u8, Drone>) -> Option<DroneAddress> {
    let mut all = drones.values();
    let first = all.next()?;
    all.next().is_none().then_some(first.address)
}

/// The fleet of a ground station and the links to it.
pub struct FleetLan {
    /// By fleet slot.
    drones: Mutex<BTreeMap<u8, Drone>>,
    /// The link the fleet table gives each slot's drone. A slot it gives none is
    /// not in here.
    wanted: Mutex<BTreeMap<u8, Carrier>>,
    /// What each drone was last heard over and as, shared with the ingest seams.
    dedupe: Arc<Mutex<Dedupe>>,
    /// Commands lost links had not sent, for the radio.
    handover: Mutex<OnAir>,
    handed_over: Notify,
    started: Instant,
    refused: AtomicU64,
}

impl FleetLan {
    /// `dedupe` is the one the radio's frames go through as well.
    pub fn new(dedupe: Arc<Mutex<Dedupe>>) -> Self {
        Self {
            drones: Mutex::default(),
            wanted: Mutex::default(),
            dedupe,
            handover: Mutex::default(),
            handed_over: Notify::new(),
            started: Instant::now(),
            refused: AtomicU64::new(0),
        }
    }

    /// Match the drones to the registry: open a link per new one, close a removed
    /// one's, and replace one whose address or key changed.
    fn reconcile(&self, fleet: Vec<Member>, ground: &Arc<Ground>) {
        let mut drones = locked(&self.drones);
        drones.retain(|_, d| fleet.contains(&d.member));
        for member in fleet {
            if drones.contains_key(&member.slot) {
                continue;
            }
            let wifi = member.lan.as_ref().map(|lan| {
                let endpoint = Endpoint {
                    mavlink: SocketAddr::from((lan.addr, MAVLINK_WS_PORT)),
                    api_key: lan.api_key.clone(),
                };
                attach(member.slot, endpoint, ground)
            });
            let address = DroneAddress::new(member.slot, &member.device_id);
            let drone = Drone {
                member,
                address,
                wifi,
            };
            drones.insert(address.slot, drone);
        }
    }

    /// Make `device_id` on `slot` the fleet's only drone, reached over the radio:
    /// for a computer with a radio of its own, which keeps no registry and knows
    /// the drone by what it hears.
    pub fn set_only_drone(&self, slot: u8, device_id: &str) {
        let address = DroneAddress::new(slot, device_id);
        let drone = Drone {
            member: Member {
                slot,
                device_id: device_id.to_owned(),
                lan: None,
            },
            address,
            wifi: None,
        };
        *locked(&self.drones) = BTreeMap::from([(slot, drone)]);
    }

    /// Make the fleet these radio-only drones, in slots 1 and up.
    #[cfg(test)]
    pub(crate) fn set_for_test(&self, device_ids: &[&str]) {
        let mut all = BTreeMap::new();
        for (slot, id) in (1u8..).zip(device_ids) {
            self.set_only_drone(slot, id);
            all.append(&mut locked(&self.drones));
        }
        *locked(&self.drones) = all;
    }

    /// One radio-only drone, `drone-0001`.
    #[cfg(test)]
    pub(crate) fn one_for_test() -> Arc<Self> {
        let lan = Self::new(Arc::default());
        lan.set_only_drone(1, "drone-0001");
        Arc::new(lan)
    }

    /// The address of the drone with this device id.
    pub fn address_of(&self, device_id: &str) -> Option<DroneAddress> {
        let drones = locked(&self.drones);
        let mut all = drones.values();
        Some(all.find(|d| d.member.device_id == device_id)?.address)
    }

    /// Whether `drone` is still in the fleet.
    pub fn has(&self, drone: DroneAddress) -> bool {
        let drones = locked(&self.drones);
        drones.get(&drone.slot).is_some_and(|d| d.address == drone)
    }

    /// The one drone `system_id` can mean now, from someone who named none.
    pub(crate) fn only_user(&self, system_id: u8) -> Option<DroneAddress> {
        self.only_user_of(&locked(&self.drones), system_id)
    }

    fn only_user_of(&self, drones: &BTreeMap<u8, Drone>, system_id: u8) -> Option<DroneAddress> {
        if let Some(only) = only(drones) {
            return self.may_use(only, system_id).then_some(only);
        }
        let dedupe = locked(&self.dedupe);
        if self.started.elapsed() < ids::SETTLED_AFTER
            && !drones.keys().all(|slot| dedupe.ids.last(*slot).is_some())
        {
            return None;
        }
        let slot = dedupe.ids.only_user(system_id, Instant::now().into_std())?;
        Some(drones.get(&slot)?.address)
    }

    /// Whether `drone` may use `system_id`: it did when it was last heard, however
    /// long ago, or was not heard yet. The frame carries the drone's address and
    /// the drone checks the id itself, so this only spares the air.
    fn may_use(&self, drone: DroneAddress, system_id: u8) -> bool {
        let last = locked(&self.dedupe).ids.last(drone.slot);
        last.is_none_or(|id| id == system_id)
    }

    /// The link that carries `drone` now; what its lost link held goes to `air`.
    fn carrier(&self, drone: &Drone, air: &mut OnAir) -> Carrier {
        let Some(wifi) = &drone.wifi else {
            return Carrier::Rtl;
        };
        let wanted = locked(&self.wanted).get(&drone.address.slot).copied();
        let mut held = Vec::new();
        let carrier = wifi.link.settle(&self.dedupe, wanted, &mut held);
        if !held.is_empty() {
            put(air, Some(drone.address), &held);
        }
        carrier
    }

    /// Settle every link, so one that nothing is sent to is left in time too.
    fn settle(&self) {
        let mut held = OnAir::new();
        for drone in locked(&self.drones).values() {
            self.carrier(drone, &mut held);
        }
        if !held.is_empty() {
            let mut handover = locked(&self.handover);
            for (to, frames) in held {
                put(&mut handover, to, &frames);
            }
            self.handed_over.notify_one();
        }
    }

    /// Take the link each drone is on from the fleet table, `None` while that is
    /// missing or old.
    fn set_table(&self, table: Option<&FleetMembers>) {
        let drones = locked(&self.drones);
        *locked(&self.wanted) = table
            .into_iter()
            .flat_map(|t| &t.members)
            .filter(|m| m.bearer != Carrier::None)
            .filter(|m| {
                let drone = drones.get(&m.slot);
                drone.is_some_and(|d| d.member.device_id == m.device_id)
            })
            .map(|m| (m.slot, m.bearer))
            .collect();
    }

    /// Wait until a lost link left commands for the radio. [`FleetLan::route`]
    /// returns them, before the frames it is given.
    pub(crate) async fn handover_ready(&self) {
        self.handed_over.notified().await;
    }

    /// Send the frames of `chunk`, from a client that named the drone `to` or
    /// none, over the hotspot where they go there, and return what is left for
    /// the radio, after what a lost link had not sent. Never waits.
    pub(crate) fn route(&self, to: Option<DroneAddress>, chunk: Vec<u8>) -> OnAir {
        let drones = locked(&self.drones);
        let mut air = std::mem::take(&mut *locked(&self.handover));
        let mut frames = Frames::new(&chunk);
        for frame in frames.by_ref() {
            let named = match (address(frame), to) {
                (Address::Fleet(id), _) => {
                    self.to_everyone(&drones, id, frame, &mut air);
                    continue;
                }
                (Address::Unnamed, to) => to.or_else(|| only(&drones)),
                (Address::System(id), Some(drone)) => self.may_use(drone, id).then_some(drone),
                (Address::System(id), None) => self.only_user_of(&drones, id),
            };
            let drone = named.and_then(|to| drones.get(&to.slot).filter(|d| d.address == to));
            let Some(drone) = drone else {
                self.refused.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            // A drone heard on neither link stays on Wi-Fi. With that connection
            // gone as well, the radio may still reach it.
            let by_wifi = self.carrier(drone, &mut air) == Carrier::Wifi;
            let wifi = drone
                .wifi
                .as_ref()
                .filter(|w| by_wifi && w.link.connected());
            match wifi {
                Some(wifi) => wifi.link.queue.push(frame),
                None => put(&mut air, Some(drone.address), frame),
            }
        }
        // Bytes that are not whole frames are for nobody in particular either.
        if to.is_none() && !frames.rest().is_empty() {
            match only(&drones) {
                Some(drone) => put(&mut air, Some(drone), frames.rest()),
                None => {
                    self.refused.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        air
    }

    /// Send a frame of message `id` to every drone.
    fn to_everyone(&self, drones: &BTreeMap<u8, Drone>, id: u32, frame: &[u8], air: &mut OnAir) {
        let mut on_wifi = true;
        for drone in drones.values() {
            on_wifi &= self.carrier(drone, air) == Carrier::Wifi;
            if let Some(wifi) = drone.wifi.as_ref().filter(|w| w.link.connected()) {
                wifi.link.queue.push(frame);
            }
        }
        if id == HEARTBEAT || !on_wifi {
            put(air, None, frame);
        }
    }

    /// Frames for one drone that were sent to nobody: the system id they name is
    /// not the drone's, or could mean several drones or none, or they name nobody
    /// while there are several. Cumulative.
    pub(crate) fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// The links as the state snapshot carries them.
    pub fn status(&self) -> Value {
        let links: Vec<Value> = locked(&self.drones)
            .values()
            .filter_map(|d| {
                let mut status = d.wifi.as_ref()?.link.status(&self.dedupe);
                status["device_id"] = Value::from(d.member.device_id.as_str());
                Some(status)
            })
            .collect();
        json!({ "links": links })
    }
}

fn attach(slot: u8, endpoint: Endpoint, ground: &Arc<Ground>) -> Attached {
    let link = Arc::new(Link::new(slot, endpoint));
    let task = tokio::spawn(link::run(link.clone(), ground.clone()));
    Attached { link, task }
}

/// Keep `lan` matched to the registry at `path` until `cancel`.
pub async fn run(lan: Arc<FleetLan>, path: PathBuf, ground: Arc<Ground>, cancel: Shutdown) {
    let every = |period| {
        let mut tick = tokio::time::interval(period);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        tick
    };
    let mut tick = every(RECONCILE_INTERVAL);
    let mut settle = every(SETTLE_INTERVAL);
    let mut table = every(TABLE_INTERVAL);
    let mut unreadable = false;
    loop {
        tokio::select! {
            _ = settle.tick() => lan.settle(),
            _ = table.tick() => {
                let run_dir = ados_protocol::paths::run_dir();
                let read = pilot_target::read_members(&run_dir, std::time::SystemTime::now());
                lan.set_table(read.as_ref());
            }
            _ = tick.tick() => match registry::load(&path).await {
                Ok(fleet) => {
                    unreadable = false;
                    lan.reconcile(fleet, &ground);
                }
                // The links in use stay up on the last registry that was read.
                Err(e) if !unreadable => {
                    unreadable = true;
                    tracing::warn!(path = %path.display(), error = %e, "fleet_lan_registry_unreadable");
                }
                Err(_) => {}
            },
            _ = cancel.wait() => break,
        }
    }
    locked(&lan.drones).clear();
}

#[cfg(test)]
mod tests;
