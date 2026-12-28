//! The radio groups' supervisor: which groups run on the adapters that are
//! plugged in, one receive loop for each, and the moves between them.
//!
//! [`AdapterDesk`] is the one place adapters are found and shared out. A group's
//! receive loop asks it at the start of every generation; it looks only at
//! adapters no other group runs on, so finding one group's adapters never
//! interrupts another's link. Adapters that appear later are shared out by the
//! same desk, and only the groups that got or gave one start over.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;
use std::sync::PoisonError;
use std::time::Instant;

use ados_link_model::config::{RadioAdaptersConfig, FIRST_GROUP};
use ados_protocol::radio_groups::RadioGroupsDoc;
use ados_radio::adapter::{
    adapter_key, AdapterPlan, DetectedAdapter, DetectionOutcome, GroupAdapters, GroupPlanner,
};
use ados_radio::backend::BackendKind;
use ados_service::progress::stall_budget;
use tokio::task::JoinHandle;

use channels::GroupChannels;
use link::{carries_link, on_the_link, shown};

use super::receive::{receive_loop, GroupLoop};
use super::*;
use crate::adapter_plan::{classify, settle, Resolution};
use crate::groups::{GroupBoard, GroupLane};
use crate::wfb_rx::{GroundBackend, GroundRadio, RadioGroup};

pub(super) mod channels;
mod link;

/// How often the supervisor advances the moves.
const STEP: Duration = Duration::from_millis(250);
/// How often it looks for plugged-in adapters.
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
/// An adapter counts as plugged in or gone once this many scans agree, so one
/// that resets on its own is left to its group.
const SCANS_TO_BELIEVE: u8 = 2;
/// The pace a group's loop marks progress at, as the service's own.
const GROUP_PROGRESS: Duration = Duration::from_secs(5);
/// How long the loops get to stop their processes and hand the adapters back.
const STOP_BUDGET: Duration = Duration::from_secs(10);

/// Beacons a drone that changed group hears at once, so it knows in time that
/// this station is there.
const ARRIVAL_CADENCE: Duration = Duration::from_millis(250);

struct Desk {
    channels: GroupChannels,
    planner: GroupPlanner,
    /// The adapters each group's generation runs on, by group.
    in_use: BTreeMap<String, Vec<DetectedAdapter>>,
    /// Every adapter the last detection found usable, in use or not. One that
    /// failed is not here, so it is tried again.
    known: BTreeSet<String>,
}

/// Finds the adapters and shares them out between the groups.
pub(super) struct AdapterDesk {
    board: Arc<GroupBoard>,
    config: std::path::PathBuf,
    /// The station's own channel, the first group's unless it is given another.
    home: u8,
    /// Held across a detection, so two groups never probe one adapter at once.
    desk: Mutex<Desk>,
    /// What the operator is told about the groups' channels.
    notes: std::sync::Mutex<Vec<String>>,
}

impl AdapterDesk {
    pub(super) fn new(
        board: Arc<GroupBoard>,
        config: std::path::PathBuf,
        channels: std::path::PathBuf,
        home: u8,
    ) -> Self {
        Self {
            board,
            config,
            home,
            desk: Mutex::new(Desk {
                channels: GroupChannels::load(channels),
                planner: GroupPlanner::default(),
                in_use: BTreeMap::new(),
                known: BTreeSet::new(),
            }),
            notes: std::sync::Mutex::default(),
        }
    }

    /// The adapters `lane`'s next generation runs on, with `backend` set to run as
    /// the group. That comes second: finding the adapters decides which groups
    /// run, and with them this one's channel and whether it may leave it.
    pub(super) async fn resolve_for(
        &self,
        lane: &GroupLane,
        backend: &mut wfb_rx::DirectGroundBackend,
        station: &WfbConfig,
    ) -> Resolution {
        let radio = backend.manager().radio().clone();
        let resolution = self.resolve(lane, radio.as_ref(), &station.interface).await;
        backend.manager_mut().run_as(station, lane);
        resolution
    }

    async fn resolve(&self, lane: &GroupLane, radio: &dyn GroundRadio, pin: &str) -> Resolution {
        let mut desk = self.desk.lock().await;
        desk.in_use.remove(lane.id());
        let (outcome, cfg, plan) = self.share_out(&mut desk, radio, pin).await;
        let resolution = if plan.len() > 1 {
            let own = plan.iter().find(|g| g.id == lane.id());
            match own.and_then(|g| AdapterPlan::new(g.adapters.clone())) {
                Some(plan) => Resolution::Ready(plan),
                None => Resolution::NoAdapter,
            }
        } else {
            classify(&outcome, &cfg, false)
        };
        if let Resolution::Ready(plan) = &resolution {
            settle(plan).await;
            desk.in_use.insert(lane.id().to_owned(), on_the_link(plan));
            lane.set_adapters(shown(plan));
        } else {
            lane.set_adapters(Vec::new());
        }
        resolution
    }

    /// Find every adapter and decide the groups. Every running group whose
    /// adapters are no longer the ones it runs on is told.
    async fn share_out(
        &self,
        desk: &mut Desk,
        radio: &dyn GroundRadio,
        pin: &str,
    ) -> (DetectionOutcome, RadioAdaptersConfig, Vec<GroupAdapters>) {
        let in_use: Vec<DetectedAdapter> = desk.in_use.values().flatten().cloned().collect();
        let outcome = radio.detect(pin, &in_use).await;
        let mut cfg = RadioAdaptersConfig::load_from(&self.config);
        desk.known = outcome
            .verified()
            .iter()
            .map(|a| a.ifname.clone())
            .collect();
        self.board.refresh_registry();
        let held = self.board.held();
        desk.channels.keep(&mut cfg, &held, self.home);
        *self.notes.lock().unwrap_or_else(PoisonError::into_inner) = desk.channels.notes.clone();
        let plan = desk
            .planner
            .plan(&outcome.verified(), &cfg, self.home, &held);
        let running: Vec<(String, u8)> = plan.iter().map(|g| (g.id.clone(), g.channel)).collect();
        self.board.set_running(&running);
        desk.channels.running(&running);
        desk.in_use.retain(|id, _| plan.iter().any(|g| g.id == *id));
        for g in &plan {
            let Some(now) = desk.in_use.get(&g.id) else {
                continue;
            };
            let now: BTreeSet<&str> = now.iter().map(adapter_key).collect();
            let planned = |a: &DetectedAdapter| now.contains(adapter_key(a));
            let link = g.adapters.iter().filter(|a| carries_link(a.role));
            let gained = link.clone().any(|a| !planned(&a.adapter));
            let kept = link.filter(|a| planned(&a.adapter)).count();
            // One that vanished ends the generation by itself, or the scan
            // reports it; here only what was shared out anew counts.
            let given_away = now.iter().any(|key| {
                plan.iter().any(|o| {
                    o.id != g.id && o.adapters.iter().any(|a| adapter_key(&a.adapter) == *key)
                })
            });
            if plan.len() > 1 && (gained || given_away || kept == 0) {
                self.board.mark_dirty(&g.id);
            }
        }
        (outcome, cfg, plan)
    }

    /// Look at what is plugged in without touching any of it, and share the
    /// adapters out again when that changes the groups. `seen` counts how often
    /// each change was seen.
    async fn scan(&self, radio: &dyn GroundRadio, pin: &str, seen: &mut BTreeMap<String, u8>) {
        let present: BTreeSet<String> = radio.present().await.into_iter().collect();
        let mut desk = self.desk.lock().await;
        // One that is plugged in again is looked at again.
        desk.known.retain(|name| present.contains(name));
        let used: BTreeMap<&str, &str> = desk
            .in_use
            .iter()
            .flat_map(|(id, on)| on.iter().map(move |a| (a.ifname.as_str(), id.as_str())))
            .collect();
        let changed: Vec<(String, Option<String>)> = present
            .iter()
            .filter(|p| !used.contains_key(p.as_str()) && !desk.known.contains(*p))
            .map(|p| (p.clone(), None))
            .chain(
                used.iter()
                    .filter(|(name, _)| !present.contains(**name))
                    .map(|(name, id)| ((*name).to_owned(), Some((*id).to_owned()))),
            )
            .collect();
        seen.retain(|name, _| changed.iter().any(|(c, _)| c == name));
        let believed: Vec<(String, Option<String>)> = changed
            .into_iter()
            .filter(|(name, _)| {
                let n = seen.entry(name.clone()).or_insert(0);
                *n = n.saturating_add(1);
                *n >= SCANS_TO_BELIEVE
            })
            .collect();
        let several = self.board.several();
        if several {
            for group in believed.iter().filter_map(|(_, id)| id.as_deref()) {
                self.board.mark_dirty(group);
            }
        }
        let new = believed.iter().filter(|(_, id)| id.is_none()).count();
        // A station with one group takes a new adapter in at its next
        // generation, unless it now has enough for a second group.
        if new > 0 && (several || self.makes_groups(&desk, new)) {
            tracing::info!(new, "ground_group_adapters_plugged_in");
            self.share_out(&mut desk, radio, pin).await;
            // One that failed its check is counted anew, and tried again.
            seen.clear();
        }
    }

    fn makes_groups(&self, desk: &Desk, new: usize) -> bool {
        let cfg = RadioAdaptersConfig::load_from(&self.config);
        let on: usize = desk.in_use.values().map(Vec::len).sum();
        ados_link_model::config::group_count(on + new, cfg.groups(self.home).len()) > 1
            || cfg.adapters.iter().any(|e| e.group.is_some())
    }
}

/// What every group's loop shares.
pub(super) struct GroupsSetup {
    pub(super) config: WfbConfig,
    pub(super) kind: BackendKind,
    pub(super) desk: Arc<AdapterDesk>,
    pub(super) presence: GsPresenceCache,
    pub(super) hop_follower: presence::HopFollower,
    pub(super) aux_counters: crate::AuxCounters,
}

struct Running {
    task: JoinHandle<()>,
    progress: MonitorProgress,
}

impl GroupsSetup {
    /// Start `id`'s receive loop on `backend`.
    fn start(
        &self,
        board: &Arc<GroupBoard>,
        id: &str,
        mut backend: wfb_rx::DirectGroundBackend,
        shutdown: &Shutdown,
    ) -> Running {
        let progress = MonitorProgress::new();
        let run = GroupLoop {
            lane: board.lane(id),
            desk: self.desk.clone(),
            presence: self.presence.clone(),
            hop_follower: (id == FIRST_GROUP).then(|| self.hop_follower.clone()),
            aux_counters: self.aux_counters.clone(),
            progress: progress.clone(),
        };
        let config = self.config.clone();
        let shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            tokio::select! {
                () = receive_loop(&config, &mut backend, run) => {}
                () = shutdown.wait() => {}
            }
            // The adapters go back to the kernel, or to the radio driver.
            if let Err(e) = backend.shut_down().await {
                tracing::warn!(error = %e, "ground_backend_shut_down_failed");
            }
        });
        Running { task, progress }
    }

    /// Run the groups until a stop signal, starting with the first one on
    /// `first`. More start as adapters allow; one whose loop wedges is replaced
    /// alone.
    pub(super) async fn run(
        self,
        board: Arc<GroupBoard>,
        first: wfb_rx::DirectGroundBackend,
        progress: MonitorProgress,
        stop: &mut StopSignals,
    ) {
        let shutdown = Shutdown::new();
        let run_dir = ados_protocol::paths::run_dir();
        // The moves a run of this service that ended was following.
        let mut before = RadioGroupsDoc::read(&run_dir);
        let radio = first.manager().radio().clone();
        let mut running = BTreeMap::from([(
            FIRST_GROUP.to_owned(),
            self.start(&board, FIRST_GROUP, first, &shutdown),
        )]);
        let arrivals = {
            let board = board.clone();
            tokio::spawn(presence::emit_loop(
                move || presence::Beacons {
                    targets: board.arrivals(),
                    hopping_off: true,
                },
                ARRIVAL_CADENCE,
            ))
        };
        let scans = tokio::spawn({
            let (desk, pin) = (self.desk.clone(), self.config.interface.clone());
            async move {
                let mut seen = BTreeMap::new();
                loop {
                    tokio::time::sleep(SCAN_INTERVAL).await;
                    desk.scan(radio.as_ref(), &pin, &mut seen).await;
                }
            }
        });

        let mut tick = tokio::time::interval(STEP);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut written: Option<Instant> = None;
        loop {
            tokio::select! {
                signal = stop.recv() => {
                    tracing::info!(signal, "stop signal received");
                    break;
                }
                _ = tick.tick() => {}
            }
            let now = tokio::time::Instant::now().into_std();
            let several = board.several();
            self.presence.hold_channels(several);
            if let Some(doc) = before.as_ref().filter(|_| several) {
                // Once the groups it names are back.
                if board.doc().groups.len() >= doc.groups.len() {
                    board.resume_moves(doc);
                    before = None;
                }
            }
            let moved = board.step_moves(|device| self.presence.heard(device), now);
            if moved || written.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(1)) {
                written = Some(now);
                self.keep(&board, &mut running, &shutdown);
                // With one group its loop is the service's; beside others a
                // wedged one is replaced here and the service goes on.
                let wedged = running
                    .values()
                    .any(|r| r.progress.since_mark() > GROUP_PROGRESS);
                if several || !wedged {
                    progress.mark();
                }
                board.refresh_registry();
                board.set_warnings(self.warnings(&board));
                board.sample(now);
                self.write(&board, &run_dir).await;
            }
        }
        scans.abort();
        arrivals.abort();
        shutdown.trigger();
        let stopping = async {
            for r in running.into_values() {
                let _ = r.task.await;
            }
        };
        if tokio::time::timeout(STOP_BUDGET, stopping).await.is_err() {
            tracing::warn!("ground_groups_did_not_stop_in_time");
        }
    }

    /// Start the groups that have no loop, stop the ones no longer configured, and
    /// replace one that ended or wedged.
    fn keep(
        &self,
        board: &Arc<GroupBoard>,
        running: &mut BTreeMap<String, Running>,
        shutdown: &Shutdown,
    ) {
        let groups = board.doc().groups;
        if groups.is_empty() {
            return;
        }
        running.retain(|id, r| {
            let configured = groups.iter().any(|g| g.id == *id);
            if !configured {
                tracing::info!(group = %id, "ground_group_removed");
                r.task.abort();
            }
            configured
        });
        for g in &groups {
            let alone = groups.len() == 1;
            let replace = match running.get(&g.id) {
                None => true,
                Some(r) if r.task.is_finished() => true,
                Some(r) => !alone && r.progress.since_mark() > stall_budget(GROUP_PROGRESS),
            };
            if !replace {
                continue;
            }
            if let Some(old) = running.remove(&g.id) {
                tracing::error!(group = %g.id, "ground_group_loop_wedged_replacing");
                old.task.abort();
            }
            tracing::info!(group = %g.id, channel = g.channel, "ground_group_starting");
            let backend = wfb_rx::ground_backend(&self.config, self.kind, RadioGroup::default());
            let started = self.start(board, &g.id, backend, shutdown);
            running.insert(g.id.clone(), started);
        }
    }

    async fn write(&self, board: &Arc<GroupBoard>, run_dir: &Path) {
        let (board, run_dir) = (board.clone(), run_dir.to_owned());
        // A file write on the reactor would hold up every group's loop.
        let _ = tokio::task::spawn_blocking(move || board.write(&run_dir)).await;
    }

    /// What an operator should know: drones on a group that does not run, and a
    /// first group that is not where drones are paired to.
    fn warnings(&self, board: &GroupBoard) -> Vec<String> {
        let doc = board.doc();
        let mut out = Vec::new();
        for id in board.held().iter().filter(|id| doc.group(id).is_none()) {
            if !doc.groups.is_empty() {
                out.push(format!(
                    "Radio group {id} has drones but does not run: too few adapters are plugged in, or it is not configured."
                ));
            }
        }
        if doc.several() {
            let notes = &self.desk.notes;
            out.extend_from_slice(&notes.lock().unwrap_or_else(PoisonError::into_inner));
        }
        let home = self.config.rendezvous_channel();
        if let Some(first) = doc.group(FIRST_GROUP).filter(|_| doc.several()) {
            if first.channel != home {
                out.push(format!(
                    "Drones pair on channel {home}, but radio group {FIRST_GROUP} is on channel {}. Set both to the same channel.",
                    first.channel
                ));
            }
        }
        out
    }
}

/// Run `task` while one radio group runs. When more start it is dropped and
/// `after` runs, once.
pub(super) async fn while_one_group<T, A, FT, FA>(board: &GroupBoard, task: T, after: A)
where
    T: Fn() -> FT,
    A: Fn() -> FA,
    FT: Future<Output = ()>,
    FA: Future<Output = ()>,
{
    let mut changed = board.subscribe();
    // Several never become one again while the service runs.
    let several = async {
        while !board.several() {
            if changed.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    };
    tokio::select! {
        () = several => after().await,
        () = task() => {}
    }
}

#[cfg(test)]
mod tests;
