//! The radio groups this ground station runs, and the drones on each.
//!
//! [`GroupBoard`] is where the independent parts of the receive plane meet: each
//! group's receive loop reports what it is doing and asks which drones it
//! serves, the supervisor says which groups run, and the board turns that into
//! the uplink port map every sender uses ([`UplinkPorts`]) and the
//! `radio-groups` document the rest of the box reads. It moves nothing itself.
//!
//! With one group the board is transparent: every drone is on it, on the
//! station's own channel and ports, whatever group the registry names.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use ados_link_model::config::{
    aux_uplink_port, control_uplink_port, WfbConfig, FIRST_DRONE_SLOT, FIRST_GROUP,
};
use ados_link_model::link_quality::LinkStats;
use ados_protocol::radio_adapters::RadioAdapterReport;
use ados_protocol::radio_groups::{
    GroupAdapter, GroupDrone, GroupMove, GroupState, MoveState, RadioGroupStatus, RadioGroupsDoc,
    UplinkPorts, RADIO_GROUPS_FILE, RADIO_GROUPS_VERSION,
};
use tokio::sync::watch;

use crate::fleet::{FleetRegistry, FLEET_REGISTRY_PATH};
use crate::wfb_rx::{fleet_slots, TX_CONTROL_PORT};

pub mod air;
mod lane;
mod lost;
mod moves;
mod state;

use air::AirShare;
pub use air::{AirMeter, AirReader};
pub use lane::GroupLane;
use lost::LostDrones;
pub use moves::Heard;
use moves::{GroupFacts, MoveTable};
use state::{runs, Facts, Group, State};

/// Why a drone cannot be moved to a group, in words for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveRefusal(pub String);

/// The groups, shared by everything in this process.
#[derive(Debug)]
pub struct GroupBoard {
    ports: UplinkPorts,
    base_aux: u16,
    registry_path: PathBuf,
    state: Mutex<State>,
    /// Bumped when the groups, their drones or a request to one changed; not for
    /// a figure or a state a group reports.
    changed: watch::Sender<u64>,
}

/// This process's groups.
pub fn board() -> &'static Arc<GroupBoard> {
    static BOARD: LazyLock<Arc<GroupBoard>> = LazyLock::new(|| {
        let config = WfbConfig::load_from(&ados_protocol::paths::config_path());
        Arc::new(GroupBoard::new(
            config.aux_tx_port,
            PathBuf::from(FLEET_REGISTRY_PATH),
        ))
    });
    &BOARD
}

impl GroupBoard {
    /// `base_aux` is the configured aux uplink port.
    pub fn new(base_aux: u16, registry_path: PathBuf) -> Self {
        Self {
            ports: UplinkPorts::live(TX_CONTROL_PORT, base_aux),
            base_aux,
            registry_path,
            state: Mutex::default(),
            changed: watch::channel(0).0,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record what a group reports: the port map and the document see it.
    fn note<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut state = self.lock();
        let out = change(&mut state);
        self.ports.publish(self.document(&state));
        out
    }

    /// Change what the groups act on, and wake every task waiting on it.
    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let out = self.note(change);
        self.wake();
        out
    }

    fn wake(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Where every sender in this process looks its port up.
    pub fn ports(&self) -> &UplinkPorts {
        &self.ports
    }

    /// Wakes when the groups, their drones or a request to one changed.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// More than one group runs, so every group stays on its own channel.
    pub fn several(&self) -> bool {
        self.lock().several()
    }

    /// The groups that run and their channels. A group that ran before keeps
    /// what it reported.
    pub fn set_running(&self, running: &[(String, u8)]) {
        let same = {
            let state = self.lock();
            state.groups.len() == running.len()
                && running
                    .iter()
                    .all(|(id, ch)| state.groups.get(id).is_some_and(|g| g.channel == *ch))
        };
        if same {
            return;
        }
        self.update(|s| {
            // A group that has to change channel, or that runs beside others
            // for the first time, starts over. One that is finding its adapters
            // right now takes the answer as it comes back.
            let turned = (running.len() > 1) != s.several();
            s.groups
                .retain(|id, _| running.iter().any(|(r, _)| r == id));
            for (id, channel) in running {
                let g = s.groups.entry(id.clone()).or_default();
                g.dirty |= turned || g.channel != *channel;
                g.channel = *channel;
            }
        });
    }

    /// What the operator should know about the groups.
    pub fn set_warnings(&self, warnings: Vec<String>) {
        if self.lock().warnings != warnings {
            self.note(|s| s.warnings = warnings);
        }
    }

    /// Read the registry again. A finished move ends once the registry names
    /// the new group.
    pub fn refresh_registry(&self) {
        let registry = FleetRegistry::load(&self.registry_path);
        if self.lock().registry == registry {
            return;
        }
        self.update(|s| {
            let done: Vec<u8> = s
                .moves
                .list()
                .into_iter()
                .filter(|m| {
                    registry
                        .slots()
                        .find(|d| d.device_id == m.device_id)
                        .is_none_or(|d| d.group_id() == m.to)
                })
                .map(|m| m.slot)
                .collect();
            for slot in done {
                s.moves.end(slot);
            }
            s.registry = registry;
        });
    }

    /// The groups that drones are registered on or are moving to.
    pub fn held(&self) -> BTreeSet<String> {
        let s = self.lock();
        let moving = s.moves.list().into_iter().map(|m| m.to);
        s.registry
            .slots()
            .map(|d| d.group_id().to_owned())
            .chain(moving)
            .collect()
    }

    /// The fleet slots `group` receives on, the first of which anchors its
    /// liveness: its own drones, those moving to or from it, and those that are
    /// looked for everywhere ([`Self::sought_on`]). Empty for a group with none.
    /// The first group always hears the slot a drone that was just paired
    /// transmits on.
    pub fn slots(&self, group: &str) -> Vec<u8> {
        let s = self.lock();
        let mut slots = own_slots(&s, group);
        slots.extend(sought_slots(&s, &slots));
        slots
    }

    /// The slots among [`Self::slots`] that `group` only listens on for a sign of
    /// the drone, which is registered elsewhere.
    pub fn sought_on(&self, group: &str) -> BTreeSet<u8> {
        let s = self.lock();
        sought_slots(&s, &own_slots(&s, group))
            .into_iter()
            .collect()
    }

    /// The drone whose link the station publishes: its slot and device id.
    pub fn shown(&self) -> Option<(u8, String)> {
        let s = self.lock();
        crate::selection::shown(&s.registry).map(|d| (d.slot, d.device_id.clone()))
    }

    /// The device id registered in `slot`.
    pub fn device_in(&self, slot: u8) -> Option<String> {
        let s = self.lock();
        let drone = s.registry.slots().find(|d| d.slot == slot);
        drone.map(|d| d.device_id.clone())
    }

    /// Each group's channel and the port of its control transmitter.
    pub fn beacons(&self) -> Vec<(u16, u8)> {
        let s = self.lock();
        s.groups
            .iter()
            .map(|(id, g)| (control_uplink_port(id, TX_CONTROL_PORT), g.channel))
            .collect()
    }

    /// The groups a moving drone has to hear at once to stay: the control port
    /// and channel of each.
    pub fn arrivals(&self) -> Vec<(u16, u8)> {
        let s = self.lock();
        let to: BTreeSet<String> = s
            .moves
            .list()
            .into_iter()
            .filter(|m| m.state == MoveState::Ready && m.settles_at_ms.is_some())
            .map(|m| m.to)
            .collect();
        to.iter()
            .filter_map(|id| {
                let g = s.groups.get(id)?;
                Some((control_uplink_port(id, TX_CONTROL_PORT), g.channel))
            })
            .collect()
    }

    /// Start moving the drone in `slot` to `to`: both groups listen for it.
    pub fn begin_move(&self, slot: u8, to: &str) -> Result<(), MoveRefusal> {
        let refuse = |why: String| Err(MoveRefusal(why));
        let shown = {
            let s = self.lock();
            if !s.several() {
                return refuse("This ground station runs one radio channel.".into());
            }
            let Some(target) = s.groups.get(to) else {
                return refuse(format!(
                    "This ground station has no radio group called {to}."
                ));
            };
            if target.state == GroupState::Down {
                return refuse(format!("Radio group {to} is not running."));
            }
            let Some(drone) = s.registry.slots().find(|d| d.slot == slot) else {
                return refuse("The drone is not registered here.".into());
            };
            let from = s.serving(drone.group_id());
            if from == to {
                return refuse(format!("The drone is already on radio group {to}."));
            }
            if s.moves
                .get(slot)
                .is_some_and(|m| m.state != MoveState::Returned)
            {
                return refuse("The drone is already moving.".into());
            }
            GroupMove {
                device_id: drone.device_id.clone(),
                from: from.to_owned(),
                slot,
                to: to.to_owned(),
                ..Default::default()
            }
        };
        self.update(|s| s.moves.begin(shown, now()));
        Ok(())
    }

    /// The drone in `slot` was told to go and decides at `settles_at_ms`.
    pub fn told_move(&self, slot: u8, settles_at_ms: u64) -> bool {
        self.update(|s| s.moves.told(slot, settles_at_ms, now()))
    }

    /// Forget the move of `slot`: the drone was never told, or refused.
    pub fn end_move(&self, slot: u8) {
        self.update(|s| s.moves.end(slot));
    }

    /// Take over the moves a previous run of this service was following, so a
    /// drone it had sent off is still listened for on both channels.
    pub fn resume_moves(&self, before: &RadioGroupsDoc) {
        let open: Vec<GroupMove> = {
            let s = self.lock();
            before
                .moves
                .iter()
                .filter(|m| m.settles_at_ms.is_some() && m.state != MoveState::Returned)
                .filter(|m| s.groups.contains_key(&m.from) && s.groups.contains_key(&m.to))
                .filter(|m| {
                    s.registry
                        .slots()
                        .any(|d| d.device_id == m.device_id && d.group_id() != m.to)
                })
                .cloned()
                .collect()
        };
        if !open.is_empty() {
            self.update(|s| {
                for m in open {
                    s.moves.begin(m, now());
                }
            });
        }
    }

    /// Advance the moves. `heard` is the last beacon of a drone, by device id.
    /// Whether any changed.
    pub fn step_moves(&self, heard: impl Fn(&str) -> Option<Heard>, now: Instant) -> bool {
        if !self.several() {
            return false;
        }
        let (moved, raised, seeks) = self.note(|s| {
            let seeks = s.seek(&heard, now);
            let mut facts = Facts {
                groups: &mut s.groups,
                raised: false,
            };
            let moved = s.moves.step(&mut facts, heard, now);
            (moved, facts.raised, seeks)
        });
        if moved || raised || seeks {
            self.wake();
        }
        moved
    }

    /// Take the airtime figures of the last second.
    pub fn sample(&self, now: Instant) {
        self.note(|s| {
            for g in s.groups.values_mut() {
                g.busy_pct = g.share.sample(&g.air, now);
            }
        });
    }

    /// The document as it stands.
    pub fn doc(&self) -> RadioGroupsDoc {
        self.document(&self.lock())
    }

    /// Write the document under `run_dir`.
    pub fn write(&self, run_dir: &Path) {
        let path = run_dir.join(RADIO_GROUPS_FILE);
        if let Err(e) = ados_protocol::sidecar::write_json_atomic(&path, &self.doc(), 0o644) {
            tracing::debug!(error = %e, "ground_radio_groups_sidecar_failed");
        }
    }

    /// The registered drones `group` serves.
    fn drones_on(&self, s: &State, id: &str, g: &Group) -> Vec<GroupDrone> {
        s.registry
            .slots()
            .filter(|d| !s.several() || s.serving(d.group_id()) == id)
            .map(|d| GroupDrone {
                device_id: d.device_id.clone(),
                mcs: g.mcs.get(&d.slot).copied(),
                slot: d.slot,
            })
            .collect()
    }

    fn document(&self, s: &State) -> RadioGroupsDoc {
        RadioGroupsDoc {
            groups: s
                .groups
                .iter()
                .map(|(id, g)| (id, g, self.drones_on(s, id, g)))
                .map(|(id, g, drones)| RadioGroupStatus {
                    adapters: g.adapters.clone(),
                    aux_port: aux_uplink_port(id, self.base_aux),
                    busy_pct: g.busy_pct,
                    channel: g.channel,
                    control_port: control_uplink_port(id, TX_CONTROL_PORT),
                    detail: g.detail.clone().or_else(|| {
                        (drones.is_empty() && runs(g)).then(|| "No drone yet.".to_owned())
                    }),
                    drones,
                    id: id.clone(),
                    loss_pct: g.loss_pct,
                    state: g.state,
                })
                .collect(),
            hopping: !s.several(),
            moves: s.moves.list(),
            v: RADIO_GROUPS_VERSION,
            warnings: s.warnings.clone(),
        }
    }

    /// `group`'s own view of the board.
    pub fn lane(self: &Arc<Self>, group: &str) -> GroupLane {
        GroupLane {
            board: self.clone(),
            id: group.to_owned(),
        }
    }

    /// Mark `group` for a fresh look at its adapters.
    pub fn mark_dirty(&self, group: &str) {
        self.update(|s| {
            if let Some(g) = s.groups.get_mut(group) {
                g.dirty = true;
            }
        });
    }
}

/// A group's own slots; a removed drone's reserved one is among them, because
/// its answer to being asked to leave comes on it.
fn own_slots(s: &State, group: &str) -> Vec<u8> {
    if !s.several() {
        return fleet_slots(&s.registry);
    }
    let mut slots: Vec<u8> = s
        .registry
        .audible()
        .filter(|d| s.serving(d.group_id()) == group)
        .map(|d| d.slot)
        .collect();
    let moving = s.moves.list();
    let coming = moving
        .iter()
        .filter(|m| m.to == group || m.from == group)
        .map(|m| m.slot)
        .chain((group == FIRST_GROUP).then_some(FIRST_DRONE_SLOT));
    for slot in coming {
        if !slots.contains(&slot) {
            slots.push(slot);
        }
    }
    slots
}

fn sought_slots(s: &State, own: &[u8]) -> Vec<u8> {
    let several = s.several();
    let elsewhere = s.sought.iter().filter(|slot| !own.contains(slot));
    elsewhere.filter(|_| several).copied().collect()
}

/// The clock the board's own timestamps are on: the supervisor's steps read it
/// too, and a paused one in a simulation moves both.
fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

#[cfg(test)]
mod tests;
