//! The receivers of one generation, supervised one by one.
//!
//! Every fleet slot has an aux receiver (the application lane) and a control
//! receiver (hop announces, presence): a linked ground station must hear
//! whatever a drone sends on those lanes. Every registered drone has a video
//! receiver too, onto its slot's own port
//! ([`video_rx_port`](super::video_rx_port), the same whatever radio group it is
//! on), and so has the primary slot, because the channel acquirer and the
//! receive watchdogs judge the radio by it. A slot that is only listened on for
//! a drone that was just paired has none. A slot whose drone is looked for on
//! every channel has only the control receiver, which hears its beacon.
//!
//! This is the one place a slot's receivers start and stop:
//! [`FleetReceivers::start`] and [`FleetReceivers::follow`] take the slots, and
//! each radio group has its own [`FleetReceivers`].
//!
//! [`FleetReceivers::tick`] asks each child once a second whether it still
//! runs and respawns the dead one alone, so one lost process costs one drone
//! one lane for a second, not the whole fleet its link. The exception is a
//! primary video receiver that dies again right after its respawn: that is the
//! adapter going away, and it ends the generation so the next one resolves the
//! adapters again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_proc::GroupChild;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::watchdog::{RxProcess, RX_HEALTH_SILENCE_THRESHOLD_S};

use super::links::ServedDrone;
use super::loops::{stats_reader_loop, StatsContext};
use super::seams::DataRxHandle;
use super::spawn::RxLane;
use super::WfbRxManager;

/// The least time between two starts of one receiver. A child that ran longer
/// is replaced at the next tick; one that cannot stay up is retried at this
/// pace.
pub const RESPAWN_SPACING: Duration = Duration::from_secs(5);

/// What to do about one child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildVerdict {
    Running,
    /// Dead, and it had been up: start it again now.
    Respawn,
    /// Dead again within [`RESPAWN_SPACING`] of its start.
    DiedYoung,
}

pub fn child_verdict(running: bool, since_start: Duration) -> ChildVerdict {
    if running {
        ChildVerdict::Running
    } else if since_start >= RESPAWN_SPACING {
        ChildVerdict::Respawn
    } else {
        ChildVerdict::DiedYoung
    }
}

/// One supervised aux or control receiver.
pub struct RxChild {
    lane: RxLane,
    /// `None` after a failed start, until the next attempt.
    proc: Option<GroupChild>,
    started_at: Instant,
}

impl RxChild {
    fn start(manager: &WfbRxManager, lane: RxLane, now: Instant) -> Self {
        let mut child = Self {
            lane,
            proc: None,
            started_at: now,
        };
        child.spawn(manager, now);
        child
    }

    fn spawn(&mut self, manager: &WfbRxManager, now: Instant) {
        self.started_at = now;
        // The dead child's group is swept before its replacement starts.
        self.proc = None;
        match manager.spawn_lane(&self.lane) {
            Ok(proc) => self.proc = Some(proc),
            Err(e) => {
                tracing::error!(error = %e, log = self.lane.log(), "ground_rx_lane_failed_to_start")
            }
        }
    }

    fn keep(&mut self, manager: &WfbRxManager, ctx: &StatsContext, now: Instant) {
        let running = self.proc.as_mut().is_some_and(GroupChild::is_running);
        let since = now.saturating_duration_since(self.started_at);
        if child_verdict(running, since) == ChildVerdict::Respawn {
            tracing::warn!(log = self.lane.log(), "ground_rx_lane_exited_respawning");
            ctx.child_restarts.fetch_add(1, Ordering::SeqCst);
            self.spawn(manager, now);
        }
    }

    /// The running process, `None` while it is down.
    pub fn pid(&self) -> Option<u32> {
        self.proc.as_ref()?.pid()
    }
}

/// One slot's video receiver with the reader of its stats stream.
pub struct SlotVideo {
    slot: u8,
    rx: Arc<DataRxHandle>,
    /// When the receiver last printed anything, on the context's clock.
    last_stdout_at: Arc<Mutex<f64>>,
    started_at: Instant,
    reader: JoinHandle<()>,
}

impl SlotVideo {
    fn start(
        manager: &WfbRxManager,
        ctx: &Arc<StatsContext>,
        slot: u8,
        now: Instant,
    ) -> std::io::Result<Self> {
        let (proc, stdout) = manager.spawn_video(slot)?;
        let last_stdout_at = Arc::new(Mutex::new(ctx.clock.monotonic()));
        let reader = tokio::spawn(stats_reader_loop(
            stdout,
            slot,
            ctx.clone(),
            last_stdout_at.clone(),
            manager.video_epochs(slot),
        ));
        Ok(Self {
            slot,
            rx: DataRxHandle::new(proc),
            last_stdout_at,
            started_at: now,
            reader,
        })
    }

    /// Replace the process and its reader, keeping the handle the watchdogs
    /// hold.
    async fn restart(
        &mut self,
        manager: &WfbRxManager,
        ctx: &Arc<StatsContext>,
        now: Instant,
    ) -> std::io::Result<()> {
        self.started_at = now;
        self.rx.kill_child();
        let (proc, stdout) = manager.spawn_video(self.slot)?;
        *self.last_stdout_at.lock().await = ctx.clock.monotonic();
        self.rx.replace(proc);
        self.reader.abort();
        self.reader = tokio::spawn(stats_reader_loop(
            stdout,
            self.slot,
            ctx.clone(),
            self.last_stdout_at.clone(),
            manager.video_epochs(self.slot),
        ));
        Ok(())
    }

    /// `primary` is the receiver the generation stands on: it ends when that
    /// one cannot be kept up, and its silence is the zombie watchdog's to
    /// judge.
    async fn keep(
        &mut self,
        manager: &WfbRxManager,
        ctx: &Arc<StatsContext>,
        primary: bool,
        now: Instant,
    ) {
        if !self.rx.is_running() {
            return;
        }
        if !primary && self.rx.child_running() {
            let silent_for = ctx.clock.monotonic() - *self.last_stdout_at.lock().await;
            if silent_for >= RX_HEALTH_SILENCE_THRESHOLD_S {
                ctx.zombie_kills.fetch_add(1, Ordering::SeqCst);
                tracing::warn!(
                    slot = self.slot,
                    silent_seconds = silent_for,
                    "ground_slot_video_zombie_detected"
                );
                self.rx.kill_child();
            }
        }
        let since = now.saturating_duration_since(self.started_at);
        match child_verdict(self.rx.child_running(), since) {
            ChildVerdict::Running => {}
            ChildVerdict::Respawn => {
                tracing::warn!(slot = self.slot, "ground_slot_video_exited_respawning");
                ctx.child_restarts.fetch_add(1, Ordering::SeqCst);
                if let Err(e) = self.restart(manager, ctx, now).await {
                    tracing::error!(error = %e, slot = self.slot, "ground_slot_video_failed_to_start");
                }
            }
            ChildVerdict::DiedYoung if primary => self.rx.end(),
            ChildVerdict::DiedYoung => {}
        }
    }
}

impl Drop for SlotVideo {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// One fleet slot's receivers.
pub struct SlotReceivers {
    pub video: Option<SlotVideo>,
    /// `None` where the drone is only looked for.
    pub aux: Option<RxChild>,
    pub control: RxChild,
}

impl SlotReceivers {
    fn start(manager: &WfbRxManager, slot: u8, sought: bool, now: Instant) -> Self {
        let [aux, control] = manager.slot_lanes(slot);
        Self {
            video: None,
            aux: (!sought).then(|| RxChild::start(manager, aux, now)),
            control: RxChild::start(manager, control, now),
        }
    }

    /// Run the aux receiver unless the drone is only looked for.
    fn turn(&mut self, manager: &WfbRxManager, slot: u8, sought: bool, now: Instant) {
        if sought {
            self.aux = None;
        } else if self.aux.is_none() {
            let [aux, _] = manager.slot_lanes(slot);
            self.aux = Some(RxChild::start(manager, aux, now));
        }
    }

    /// The running aux receiver's process.
    pub fn aux_pid(&self) -> Option<u32> {
        self.aux.as_ref()?.pid()
    }

    /// The running video receiver's process.
    pub fn video_pid(&self) -> Option<u32> {
        self.video.as_ref()?.rx.pid()
    }
}

/// The slots a group receives on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotSet {
    pub slots: BTreeSet<u8>,
    /// Those a registered drone holds, whose video is received.
    pub registered: BTreeSet<u8>,
    /// Those whose drone is registered elsewhere and looked for here.
    pub sought: BTreeSet<u8>,
}

/// Every receiver of one generation. Dropping it stops them all.
pub struct FleetReceivers<'m> {
    manager: &'m WfbRxManager,
    ctx: Arc<StatsContext>,
    primary: u8,
    primary_rx: Arc<DataRxHandle>,
    primary_stdout_at: Arc<Mutex<f64>>,
    slots: BTreeMap<u8, SlotReceivers>,
    /// The slots whose video is received, besides the primary.
    video: BTreeSet<u8>,
    provisional: Vec<RxChild>,
}

impl<'m> FleetReceivers<'m> {
    /// Start the receivers of `primary` and of every other slot in `set`. Fails
    /// when the primary's video receiver cannot start; any other receiver that
    /// cannot is retried by the tick.
    pub fn start(
        manager: &'m WfbRxManager,
        ctx: Arc<StatsContext>,
        primary: u8,
        set: &SlotSet,
        now: Instant,
    ) -> std::io::Result<Self> {
        let video = SlotVideo::start(manager, &ctx, primary, now)?;
        let primary_rx = video.rx.clone();
        let primary_stdout_at = video.last_stdout_at.clone();
        let sought = |slot: u8| set.sought.contains(&slot);
        let mut first = SlotReceivers::start(manager, primary, sought(primary), now);
        first.video = Some(video);
        let mut slots = BTreeMap::from([(primary, first)]);
        for &slot in set.slots.iter().filter(|s| **s != primary) {
            slots.insert(slot, SlotReceivers::start(manager, slot, sought(slot), now));
        }
        let provisional = manager
            .provisional_lanes()
            .into_iter()
            .map(|lane| RxChild::start(manager, lane, now))
            .collect();
        Ok(Self {
            manager,
            ctx,
            primary,
            primary_rx,
            primary_stdout_at,
            slots,
            video: set.registered.clone(),
            provisional,
        })
    }

    /// The primary video receiver the generation stands on.
    pub fn primary_rx(&self) -> Arc<DataRxHandle> {
        self.primary_rx.clone()
    }

    /// When the primary video receiver last printed anything.
    pub fn primary_stdout_at(&self) -> Arc<Mutex<f64>> {
        self.primary_stdout_at.clone()
    }

    pub fn slot(&self, slot: u8) -> Option<&SlotReceivers> {
        self.slots.get(&slot)
    }

    /// The slots whose aux and control receivers run.
    pub fn listening(&self) -> BTreeSet<u8> {
        self.slots
            .iter()
            .filter(|(_, rx)| rx.aux_pid().is_some() && rx.control.pid().is_some())
            .map(|(slot, _)| *slot)
            .collect()
    }

    /// Follow the registry: stop the receivers of released slots and start
    /// those of new ones, without touching any other drone's. False when the
    /// primary itself was released, which takes a new generation.
    ///
    /// Beside other radio groups a drone leaves its group by being moved, and
    /// the drones that stay must not notice: the primary's receivers then stay
    /// as the generation's anchor, hearing nothing, while the group has any
    /// other drone.
    pub fn follow(&mut self, set: &SlotSet, now: Instant) -> bool {
        let released = !set.slots.contains(&self.primary);
        if released && (set.slots.is_empty() || !self.ctx.lane.one_of_several()) {
            tracing::info!(primary_slot = self.primary, "ground_primary_slot_released");
            return false;
        }
        let primary = self.primary;
        self.slots.retain(|slot, _| {
            let keep = *slot == primary || set.slots.contains(slot);
            if !keep {
                tracing::info!(slot, "ground_slot_rx_despawned");
            }
            keep
        });
        let manager = self.manager;
        for &slot in &set.slots {
            let sought = set.sought.contains(&slot);
            self.slots
                .entry(slot)
                .or_insert_with(|| {
                    tracing::info!(slot, sought, "ground_slot_rx_spawned");
                    SlotReceivers::start(manager, slot, sought, now)
                })
                .turn(manager, slot, sought, now);
        }
        if self.video != set.registered {
            self.video.clone_from(&set.registered);
        }
        true
    }

    /// The 1 Hz pass: report by `served`, run the video receivers that are
    /// wanted and only those, and respawn every child that died.
    pub async fn tick(&mut self, served: ServedDrone, now: Instant) {
        self.ctx.links.serve(served);
        for child in &mut self.provisional {
            child.keep(self.manager, &self.ctx, now);
        }
        for (&slot, rx) in &mut self.slots {
            if let Some(aux) = &mut rx.aux {
                aux.keep(self.manager, &self.ctx, now);
            }
            rx.control.keep(self.manager, &self.ctx, now);
            let primary = slot == self.primary;
            if !primary && !self.video.contains(&slot) {
                if rx.video.take().is_some() {
                    tracing::info!(slot, "ground_slot_video_stopped");
                }
            } else if let Some(video) = rx.video.as_mut() {
                video.keep(self.manager, &self.ctx, primary, now).await;
            } else {
                match SlotVideo::start(self.manager, &self.ctx, slot, now) {
                    Ok(video) => {
                        rx.video = Some(video);
                        tracing::info!(slot, "ground_slot_video_brought_up");
                    }
                    Err(e) => {
                        tracing::error!(error = %e, slot, "ground_slot_video_failed_to_start")
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dead_child_is_replaced_at_once_unless_it_only_just_started() {
        let young = RESPAWN_SPACING - Duration::from_millis(1);
        assert_eq!(child_verdict(true, Duration::ZERO), ChildVerdict::Running);
        assert_eq!(child_verdict(true, RESPAWN_SPACING), ChildVerdict::Running);
        assert_eq!(child_verdict(false, young), ChildVerdict::DiedYoung);
        assert_eq!(child_verdict(false, RESPAWN_SPACING), ChildVerdict::Respawn);
    }
}
