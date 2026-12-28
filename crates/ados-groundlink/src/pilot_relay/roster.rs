//! Which registered drone a surface's frame is for, and which link reaches it.
//!
//! A drone is its device id. Its MAVLink system id plays no part here: two
//! drones may share one, and it changes hands. Over the hotspot a frame takes
//! the drone's own connection, and over the radio it carries the drone's
//! [`DroneAddress`].

use std::sync::{Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard};
use std::time::Duration;

use ados_link_model::fleet_members::{Bearer, FleetMembers};
use ados_link_model::link_choice::RADIO_HEARD_FOR;
use ados_protocol::aux_mux::DroneAddress;
use ados_protocol::pilot;
use bytes::Bytes;
use tokio::sync::broadcast;

use super::leg::{HandedOver, Leg};
use crate::aux_consumer::AuxCounters;
use crate::aux_peers::AuxPeerCache;
use crate::fleet::{FleetRegistry, LanLink};

/// Why a frame was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// No drone named, and not exactly one registered, or the one the connection
    /// was for is gone.
    Required,
    /// The named drone is not registered.
    Unknown,
    /// The drone is known, but neither link hears it.
    Unreachable,
    /// The drone is on the radio and too old for commands that name it there.
    Outdated,
    /// The drone is on the radio and the radio's uplink takes nothing.
    RadioDown,
}

impl Refusal {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Required => pilot::TARGET_REQUIRED,
            Self::Unknown => pilot::TARGET_UNKNOWN,
            Self::Unreachable => pilot::TARGET_UNREACHABLE,
            Self::Outdated => pilot::TARGET_OUTDATED,
            Self::RadioDown => "aux_unavailable",
        }
    }
}

/// The link one frame takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Link {
    Hotspot,
    Radio,
}

/// The drone a frame is for and how it can be reached.
pub(super) struct Route {
    pub(super) address: DroneAddress,
    /// The hotspot leg of a drone that joined the hotspot, open or not.
    pub(super) leg: Option<Arc<Leg>>,
    /// The one link that takes its frames; `None` when neither hears it.
    pub(super) link: Option<Link>,
    pub(super) radio_heard: bool,
    /// What a lost leg had not sent: it goes up the radio first.
    pub(super) held: Vec<HandedOver>,
}

/// One `state` message, from the drone on `slot` over `link`.
#[derive(Debug, Clone)]
pub(super) struct Heard {
    pub(super) slot: u8,
    pub(super) link: Link,
    pub(super) body: Bytes,
}

/// One registered drone.
struct Drone {
    address: DroneAddress,
    device_id: String,
    lan: Option<LanLink>,
    leg: Option<Arc<Leg>>,
    /// The link the fleet table gives it, `None` while it gives none or there is
    /// no table.
    table_bearer: Option<Bearer>,
}

/// How long ago each slot's autopilot was heard on the radio.
type Radio = [(u8, Duration)];

impl Drone {
    /// Which link takes its frames now, `heard` being the drones on the radio.
    /// A drone without a leg has only the radio.
    fn link(&self, heard: &Radio, held: &mut Vec<HandedOver>) -> Option<Link> {
        let radio = heard
            .iter()
            .any(|(slot, age)| *slot == self.address.slot && *age < RADIO_HEARD_FOR);
        let carrier = match &self.leg {
            Some(leg) => leg.settle(radio, self.table_bearer, held),
            None if radio => Bearer::Rtl,
            None => Bearer::None,
        };
        match carrier {
            Bearer::Wifi => Some(Link::Hotspot),
            Bearer::Rtl => Some(Link::Radio),
            Bearer::None => None,
        }
    }

    fn leg_live(&self) -> bool {
        self.leg.as_ref().is_some_and(|l| l.live())
    }
}

fn find<'a>(drones: &'a [Drone], device_id: &str) -> Result<&'a Drone, Refusal> {
    let mut all = drones.iter();
    all.find(|d| d.device_id == device_id)
        .ok_or(Refusal::Unknown)
}

/// The drone one connection means by naming none: the fleet's only one when it
/// first asked, and never another. A surface still shows that drone after another
/// has taken its place.
#[derive(Default)]
pub(super) struct Unnamed(OnceLock<String>);

impl Unnamed {
    /// The device id of the drone a frame of this connection is for.
    pub(super) fn or_named(
        &self,
        roster: &Roster,
        named: Option<String>,
    ) -> Result<String, Refusal> {
        if let Some(id) = named {
            return Ok(id);
        }
        let drones = roster.drones();
        let id = match (self.0.get(), drones.as_slice()) {
            (Some(id), all) => find(all, id).map_err(|_| Refusal::Required)?,
            (None, [only]) => only,
            (None, _) => return Err(Refusal::Required),
        };
        Ok(self.0.get_or_init(|| id.device_id.clone()).clone())
    }
}

/// The registered drones and their hotspot legs.
pub(super) struct Roster {
    peers: AuxPeerCache,
    drones: RwLock<Vec<Drone>>,
    states: broadcast::Sender<Heard>,
    counters: AuxCounters,
    /// The port every drone serves its pilot stream on.
    port: u16,
}

/// Where an agent serves its API.
const API_PORT: u16 = 8080;

impl Roster {
    pub(super) fn new(
        peers: AuxPeerCache,
        states: broadcast::Sender<Heard>,
        counters: AuxCounters,
    ) -> Self {
        Self {
            peers,
            drones: RwLock::new(Vec::new()),
            states,
            counters,
            port: API_PORT,
        }
    }

    #[cfg(test)]
    pub(super) fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    fn drones(&self) -> RwLockReadGuard<'_, Vec<Drone>> {
        self.drones.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn on_radio(&self) -> Vec<(u8, Duration)> {
        let heard = self.peers.heard_system_ids().into_iter();
        heard.map(|(slot, _, age)| (slot, age)).collect()
    }

    /// Take the registered drones from the registry. A drone that is still
    /// there on the same address with the same key keeps its open leg.
    pub(super) fn set_fleet(&self, registry: &FleetRegistry) {
        let mut drones = self.drones.write().unwrap_or_else(PoisonError::into_inner);
        let mut old = std::mem::take(&mut *drones);
        *drones = registry
            .slots()
            .map(|s| {
                let kept = old
                    .iter()
                    .position(|d| d.address.slot == s.slot && d.device_id == s.device_id)
                    .map(|i| old.swap_remove(i));
                let same_link = kept.as_ref().is_some_and(|d| d.lan == s.lan);
                match kept {
                    Some(kept) if same_link => kept,
                    kept => Drone {
                        address: DroneAddress::new(s.slot, &s.device_id),
                        device_id: s.device_id.clone(),
                        lan: s.lan.clone(),
                        leg: self.leg(s.slot, &s.lan),
                        table_bearer: kept.and_then(|d| d.table_bearer),
                    },
                }
            })
            .collect();
    }

    fn leg(&self, slot: u8, lan: &Option<LanLink>) -> Option<Arc<Leg>> {
        let lan = lan.as_ref()?;
        Some(Arc::new(Leg::spawn(
            slot,
            (lan.addr, self.port).into(),
            lan.api_key.clone(),
            self.states.clone(),
            self.counters.clone(),
        )))
    }

    /// Take the link the fleet table gives each drone, `None` while it is
    /// missing or old: then nobody decides on the way back to the hotspot.
    pub(super) fn set_members(&self, table: Option<&FleetMembers>) {
        let mut drones = self.drones.write().unwrap_or_else(PoisonError::into_inner);
        for d in drones.iter_mut() {
            let mut rows = table.iter().flat_map(|t| &t.members);
            d.table_bearer = rows
                .find(|m| m.device_id == d.device_id)
                .map(|m| m.bearer)
                .filter(|b| *b != Bearer::None);
        }
    }

    /// Settle every drone's link, so that one nothing is sent to is moved in
    /// time too. What lost legs still held comes back with the drone's address.
    pub(super) fn settle(&self) -> Vec<(DroneAddress, HandedOver)> {
        let heard = self.on_radio();
        let mut all = Vec::new();
        for d in self.drones().iter() {
            let mut held = Vec::new();
            d.link(&heard, &mut held);
            all.extend(held.into_iter().map(|h| (d.address, h)));
        }
        all
    }

    /// Whether the drone at `to` said that it is too old for frames that name it.
    pub(super) fn outdated(&self, to: DroneAddress) -> bool {
        let drones = self.drones();
        let drone = drones.iter().find(|d| d.address == to);
        drone.is_some_and(|d| self.peers.takes_addressed(&d.device_id) == Some(false))
    }

    /// The drone `target` names and how it can be reached.
    pub(super) fn route(&self, target: &str) -> Result<Route, Refusal> {
        let heard = self.on_radio();
        let drones = self.drones();
        let drone = find(&drones, target)?;
        let mut held = Vec::new();
        Ok(Route {
            address: drone.address,
            leg: drone.leg.clone(),
            link: drone.link(&heard, &mut held),
            radio_heard: heard.iter().any(|(slot, _)| *slot == drone.address.slot),
            held,
        })
    }

    /// A subscriber wants this drone's state: keep its leg open.
    pub(super) fn want(&self, target: &str) {
        if let Ok(Drone { leg: Some(leg), .. }) = find(&self.drones(), target) {
            leg.want();
        }
    }

    /// Whether a subscriber of `target` gets this state. The trimmed
    /// state off the radio only repeats the fuller one of an open leg.
    pub(super) fn shows(&self, target: &str, heard: &Heard) -> bool {
        find(&self.drones(), target).is_ok_and(|d| {
            d.address.slot == heard.slot && (heard.link == Link::Hotspot || !d.leg_live())
        })
    }
}
