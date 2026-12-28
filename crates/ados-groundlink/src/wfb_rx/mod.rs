//! Ground-side `WfbRxManager`: the receive run loop.
//!
//! Spawns the radio C subprocesses the receive side needs and drives the
//! liveness machinery from chunk 2. The receive half is PER FLEET SLOT: the
//! ground station runs one video / aux / control receiver for every registered
//! drone, all bound to the same interface. That is legal because `wfb_rx` opens
//! a promiscuous, non-exclusive pcap handle and compiles a per-instance kernel
//! BPF on `channel_id` (`vendor/wfb-ng/src/rx.cpp:70,84`), so N drones need N
//! receivers, not N radios. The transmit half is SINGULAR: one control TX and
//! one aux TX keyed to the ground station's own slot 0, which every drone on
//! the channel receives, so a command for all of them is one transmission
//! rather than N. A station with several radio groups ([`crate::groups`]) runs
//! all of this once per group, each on its own channel, adapters and uplink
//! ports, and each manager here knows only its own.
//!
//! Per slot S (`link_id(fleet_id, S)`):
//!   - **data RX** `wfb_rx -p 0 -i <link> -c 127.0.0.1 -u <VIDEO_RX_PORT_BASE+S>
//!     -K <rx.key> -l 1000 <iface>` decodes the FEC video stream. It
//!     runs for every registered slot, and for the primary slot, whose liveness
//!     anchors the generation. The shown slot's per-second `PKT`/`RX_ANT`
//!     stats lines are the published link.
//!   - **rx control** `wfb_rx -p 1 -i <link> -c 127.0.0.1 -u
//!     <CONTROL_RX_PORT_BASE+S> …` decodes inbound HopAnnounce/Presence frames
//!     onto the port the presence listener binds for that slot.
//!   - **aux RX** `wfb_rx -p 2 -i <link> -c 127.0.0.1 -u <AUX_RX_PORT_BASE+S> …`
//!     decodes the general-purpose application lane the drone radiates on
//!     `-p 2`, delivering to the port that slot's aux consumer binds. This is
//!     the lane anything other than video and the tiny control frames rides, so
//!     it is spawned unconditionally: a linked ground station has to be able to
//!     receive whatever the drone sends it.
//!
//! Ground-station transmit, once per radio group (`link_id(fleet_id, 0)`; the
//! ports are the first group's):
//!   - **tx control** `wfb_tx -p 1 -i <link> -u 5810 -K <rx.key> -k 1 -n 2
//!     -B 20 -M <control mcs> <iface>` transmits HopAck/Presence back over the air from
//!     the loopback ingress 5810.
//!   - **aux TX** `wfb_tx -p 3 -i <link> -u 5602 …` carries the uplink half of
//!     the aux pair.
//!
//! A ground on a fleet other than the default one also serves the default
//! fleet's first slot, where a drone it auto-paired waits until it is told its
//! address ([`provisional_links`]): an aux and a control receiver on
//! `link_id(1, 1)` decoding onto their own ports (`PROVISIONAL_AUX_RX_PORT`,
//! `PROVISIONAL_CONTROL_RX_PORT`, never slot 1's), and a provisional aux TX on
//! `link_id(1, 0)` fed from `PROVISIONAL_UPLINK_PORT`, over which the control
//! surface delivers that drone its fleet id and slot.
//!
//! Every child runs as an `ados_proc::GroupChild` (its own process group,
//! killed as a group on teardown or drop), so the orphan-child bug class is
//! structurally impossible here; the GS-specific arg sets live in `args`.
//! A receiver that dies is respawned alone (`receivers`). The run loop wires
//! the stats streams into the valid-packet watchdog (its counter/presence/acquirer seams)
//! and the acquirer, writes the ground `wfb-stats.json` sidecar, and runs the
//! stdout-silence zombie watchdog.
//!
//! Module layout:
//! - `args`: the receive-chain arg builders, ports, `DEFAULT_REG_DOMAIN`, and
//!   the shared rx-key path.
//! - `seams`: the shared counter / channel setters / clock / data-RX handle
//!   that implement the watchdog + acquirer seams, plus the live-channel read.
//! - `stats`: `build_gs_stats` + the reg-blocked sidecar writer.
//! - `adapter_stats`: the per-adapter receive counters and the diversity block.
//! - `links`: the measured link of every slot, and which slot is served.
//! - `loops`: the stdout stats reader + the stdout-silence zombie watchdog.
//! - `prepare`: interface bring-up on every WFB adapter.
//! - `receivers`: the per-slot receivers, supervised one by one.
//! - `spawn`: how each receiver and transmitter process is started.
//! - `ground_tx`: the ground transmitters, started and stopped as one.
//! - `backend`: the radio backend seam the receive loop drives (bring-up,
//!   retune, plane counters, shutdown) over this manager.
//! - this module root: the `WfbRxManager` (config + resolved adapters +
//!   watchdog assembly).
//!
//! Every receiver listens on all receiving adapters at once (`wfb_rx` combines
//! their frames before FEC decode); the transmitters run on the one transmit
//! adapter the role resolver selects.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ados_link_model::config::WfbConfig;
use ados_radio::adapter::AdapterPlan;
use ados_radio::reg_gate::Posture;

use crate::acquire::{ChannelAcquirer, ChannelSetter};
use crate::groups::{AirMeter, GroupLane};
use crate::watchdog::{
    Clock, FileLockedChannelHint, LockedChannelHint, PresenceCache, ValidPacketWatchdog,
};

pub mod adapter_stats;
pub mod args;
pub mod backend;
mod ground_tx;
pub mod links;
pub mod loops;
mod prepare;
pub mod radio;
pub mod receivers;
pub mod seams;
mod spawn;
pub mod stats;

pub use adapter_stats::AdapterStatsTracker;
pub use args::{
    aux_rx_port, control_rx_port, data_rx_args, gs_aux_rx_args, gs_aux_tx_args, gs_rx_control_args,
    gs_tx_control_args, video_rx_port, AUX_TX_PORT, DEFAULT_REG_DOMAIN, RX_HEALTH_POLL_INTERVAL_S,
    TX_CONTROL_PORT,
};
pub use backend::{
    ground_backend, select_ground_kind, DirectGroundBackend, GroundBackend, GroundPlanes,
};
pub use ground_tx::{GroundTx, TxStdout};
pub use links::{ServedDrone, SlotLinks};
pub use loops::{stats_reader_loop, zombie_watchdog, StatsContext};
pub use radio::{GroundRadio, IfaceBringUp, KernelRadio, Program};
pub use receivers::{FleetReceivers, SlotSet};
pub use seams::{
    DataRxHandle, GroupChannelSetter, IwChannelSetter, RadioGroup, SharedValidCounter, SystemClock,
};
pub use spawn::ground_epochs;
pub(crate) use spawn::spawn_wfb;
pub use stats::{
    build_gs_stats, write_blocked_unpaired_sidecar, write_no_adapter_sidecar,
    write_no_injection_sidecar, write_reg_blocked_sidecar, GsAdapterInfo, GsChannelTruth,
    GsRegSnapshot,
};

// Re-exported so the run loop can build the shared receive-health seam through
// the same module that owns the stats reader.
pub use crate::watchdog::SharedRxHealth;

/// The fleet slots this ground station receives on: the registered slots
/// ascending, then [`FIRST_DRONE_SLOT`] when no drone holds it.
///
/// The first element is the PRIMARY (its video RX anchors the generation's
/// liveness), so it is the lowest REGISTERED slot whenever there is one: a
/// listen-only slot with nobody on it must never be what the watchdog judges
/// the link by. An empty registry resolves to [`FIRST_DRONE_SLOT`] alone.
///
/// [`FIRST_DRONE_SLOT`] is always heard because it is where a drone that holds
/// a pair key but no issued slot transmits (an auto-paired drone): the ground
/// must decode its presence beacon to enrol it and deliver the slot its
/// registry issues. Without it, a ground whose registry no longer holds slot 1
/// (that drone released, the rest still registered) would be deaf to every
/// newly bound drone, and that drone's radio would never learn its address.
pub fn fleet_slots(registry: &crate::fleet::FleetRegistry) -> Vec<u8> {
    let mut slots: Vec<u8> = registry.audible().map(|s| s.slot).collect();
    if !slots.contains(&FIRST_DRONE_SLOT) {
        slots.push(FIRST_DRONE_SLOT);
    }
    slots
}

/// How many aircraft a hop frame decoded on `slot` speaks for the fleet of:
/// the registered drones, plus the sender itself when its slot is not
/// registered (a drone on the provisional slot is one more transmitter the
/// receive radio serves). Counted from the registry rather than from
/// [`fleet_slots`], whose provisional listen slot is not an aircraft.
pub fn hop_fleet_size(registry: &crate::fleet::FleetRegistry, slot: u8) -> usize {
    let registered = registry.slots().count();
    let sender_registered = registry.slots().any(|s| s.slot == slot);
    registered + usize::from(!sender_registered)
}

/// The slot `FleetRegistry::allocate` issues first, the slot an empty registry
/// falls back to, and the provisional slot an unissued drone transmits on.
pub use ados_link_model::config::FIRST_DRONE_SLOT;

/// The default-fleet addresses a ground station off the default fleet serves
/// beside its own: where a drone it paired but has not yet addressed
/// transmits, and the ground `link_id` that drone's uplink receivers key to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProvisionalLinks {
    /// `link_id(DEFAULT_FLEET_ID, FIRST_DRONE_SLOT)`: the aux and control
    /// receivers listen here.
    pub drone: u32,
    /// `link_id(DEFAULT_FLEET_ID, SLOT_GROUND)`: the provisional aux uplink
    /// transmits here.
    pub ground: u32,
}

/// [`ProvisionalLinks`] for a ground on `fleet_id`, `None` on the default
/// fleet (its own first slot and uplink already are those addresses).
///
/// An auto-pair bind carries no fleet id, so the drone it pairs comes up on
/// the default fleet's first slot; a ground on another fleet hears it only
/// here, enrols it from its beacon, and delivers it the fleet id and slot to
/// move onto over the provisional uplink.
pub fn provisional_links(fleet_id: u16) -> Option<ProvisionalLinks> {
    use ados_link_model::config::{link_id, provisional_fleet, SLOT_GROUND};
    provisional_fleet(fleet_id).map(|fleet| ProvisionalLinks {
        drone: link_id(fleet, FIRST_DRONE_SLOT),
        ground: link_id(fleet, SLOT_GROUND),
    })
}

/// The receive manager. Holds the config + the shared liveness state the run
/// loop wires together.
pub struct WfbRxManager {
    config: WfbConfig,
    /// The transmit adapter (the primary interface the sidecar reports and
    /// the channel acquirer retunes through the group setter).
    interface: String,
    /// The interfaces every receiver listens on, in `wfb_rx` order.
    rx_ifaces: Vec<String>,
    /// Every WFB interface (transmit first), the set bring-up configures.
    radio_ifaces: Vec<String>,
    /// The resolved adapter layout, `None` until the run loop resolves one.
    plan: Option<AdapterPlan>,
    channel: u8,
    /// The selected receive adapter's facts, surfaced on every sidecar write.
    adapter: GsAdapterInfo,
    /// The regulatory-permitted channel set for the receive interface, resolved
    /// once `prepare_interfaces` has applied the domain + read the wiphy back.
    /// Empty until then (and on a board where the set cannot be determined); the
    /// acquirer treats an empty set as "do not restrict".
    enabled_channels: BTreeSet<u8>,
    /// The regulatory picture (live domain + verified + permitted set) resolved
    /// by `prepare_interfaces`, surfaced on every sidecar write so the panel
    /// sees the same regulatory truth as the drone. Default (unknown) until
    /// prepared.
    reg_snapshot: GsRegSnapshot,
    /// The regulatory posture `prepare_interfaces` brought the interfaces up
    /// under. `None` until it first runs.
    posture: Option<Posture>,
    /// How the adapters are reached: monitor mode, or the radio driver.
    radio: Arc<dyn GroundRadio>,
    /// The loopback ingress of its control transmitter.
    control_tx_port: u16,
    /// The group stays on its channel: other groups run beside it.
    fixed_channel: bool,
    /// The group is the first one, which hears drones waiting for an address.
    first_group: bool,
    /// Ends its log file names, empty for the first group.
    log_suffix: String,
    /// The session epoch its transmitters last claimed.
    tx_epoch: Arc<AtomicU64>,
    /// Where its receivers tally the airtime they hear.
    air: AirMeter,
}

impl WfbRxManager {
    /// A manager on the kernel monitor-mode radios.
    pub fn new(config: WfbConfig) -> Self {
        Self::with_radio(config, Arc::new(KernelRadio))
    }

    pub fn with_radio(config: WfbConfig, radio: Arc<dyn GroundRadio>) -> Self {
        // Tune the channel the regulatory gate verifies: the rendezvous channel
        // (the operator's home, or the optional pin). The drone tunes the same.
        let channel = config.rendezvous_channel();
        let interface = config.interface.clone();
        Self {
            config,
            rx_ifaces: vec![interface.clone()],
            radio_ifaces: vec![interface.clone()],
            interface,
            plan: None,
            channel,
            adapter: GsAdapterInfo::default(),
            enabled_channels: BTreeSet::new(),
            reg_snapshot: GsRegSnapshot::default(),
            posture: None,
            radio,
            control_tx_port: TX_CONTROL_PORT,
            fixed_channel: false,
            first_group: true,
            log_suffix: String::new(),
            tx_epoch: Arc::default(),
            air: AirMeter::default(),
        }
    }

    /// Run as `lane`'s group: on its channel and uplink ports. `base` is the
    /// station's own config.
    pub fn run_as(&mut self, base: &WfbConfig, lane: &GroupLane) {
        self.config = lane.config(base);
        self.channel = self.config.rendezvous_channel();
        self.control_tx_port = lane.control_port();
        self.fixed_channel = lane.one_of_several();
        self.first_group = lane.id() == ados_link_model::config::FIRST_GROUP;
        self.log_suffix = if self.first_group {
            String::new()
        } else {
            format!("-{}", lane.id())
        };
        self.air = lane.air();
    }

    /// The config this group runs.
    pub fn config(&self) -> &WfbConfig {
        &self.config
    }

    /// Whether this group's radio never leaves its channel.
    #[cfg(test)]
    pub(crate) fn keeps_channel(&self) -> bool {
        self.fixed_channel
    }

    /// The session epoch the transmitters last started on, 0 before that.
    pub fn tx_epoch(&self) -> u64 {
        self.tx_epoch.load(Ordering::Relaxed)
    }

    /// The radio backend the adapters are reached through.
    pub fn radio(&self) -> &Arc<dyn GroundRadio> {
        &self.radio
    }

    /// The regulatory picture resolved by `prepare_interfaces`. Default
    /// (unknown) until that runs.
    pub fn reg_snapshot(&self) -> &GsRegSnapshot {
        &self.reg_snapshot
    }

    /// The regulatory posture resolved by the last `prepare_interfaces`, `None`
    /// before it first ran.
    pub fn posture(&self) -> Option<&Posture> {
        self.posture.as_ref()
    }

    /// The rendezvous (meeting) channel for this receive plane — the operator's
    /// home, or the optional rendezvous pin. Both rigs derive it identically.
    pub fn rendezvous_channel(&self) -> u8 {
        self.config.rendezvous_channel()
    }

    /// The transmit adapter's interface (the primary one).
    pub fn interface(&self) -> &str {
        &self.interface
    }

    /// The interfaces every receiver listens on, in `wfb_rx` order.
    pub fn rx_ifaces(&self) -> &[String] {
        &self.rx_ifaces
    }

    /// Every WFB interface, transmit adapter first.
    pub fn radio_ifaces(&self) -> &[String] {
        &self.radio_ifaces
    }

    /// The resolved adapter layout, `None` until one was set.
    pub fn plan(&self) -> Option<&AdapterPlan> {
        self.plan.as_ref()
    }

    pub fn channel(&self) -> u8 {
        self.channel
    }

    /// The regulatory-permitted channel set resolved by `prepare_interfaces`.
    /// Empty until that runs, or on a board where the wiphy channel list could
    /// not be read.
    pub fn enabled_channels(&self) -> &BTreeSet<u8> {
        &self.enabled_channels
    }

    /// Set the selected-adapter facts (chipset, injection verdict, USB link
    /// health) so every sidecar write carries the same stranded-link signal the
    /// manager holds.
    pub fn set_adapter(&mut self, adapter: GsAdapterInfo) {
        self.adapter = adapter;
    }

    /// The selected-adapter facts resolved by the run loop. Default (unknown
    /// chipset, no injection claim, no USB reading) until an adapter is chosen.
    pub fn adapter(&self) -> &GsAdapterInfo {
        &self.adapter
    }

    /// Adopt the adapter layout the run loop resolved. The receive chain, the
    /// bring-up and the sidecar all read it here, rather than a config value
    /// that is empty when no external detector populated it.
    pub fn set_plan(&mut self, plan: &AdapterPlan) {
        self.interface = plan.tx().ifname().to_string();
        self.rx_ifaces = plan.rx_ifaces();
        self.radio_ifaces = plan.radio_ifaces();
        self.plan = Some(plan.clone());
    }

    /// The fleet this receive plane belongs to. Every `link_id` the chain is
    /// keyed with is derived from it.
    pub fn fleet_id(&self) -> u16 {
        self.config.fleet_id
    }

    /// Build the chunk-2 watchdog for this receive generation, wired to the
    /// shared counter + presence cache + a fresh acquirer over the supplied
    /// channel setter. The caller owns the lifecycle (one generation per
    /// `wfb_rx` spawn, matching the Python "fresh acquirer each run").
    pub fn build_watchdog(
        &self,
        counter: SharedValidCounter,
        presence: Arc<dyn PresenceCache>,
        rx: Arc<DataRxHandle>,
        clock: Arc<dyn Clock>,
        setter: Arc<dyn ChannelSetter>,
        hint: Arc<dyn LockedChannelHint>,
    ) -> ValidPacketWatchdog {
        // Feed the regulatory-permitted channel set resolved by
        // `prepare_interfaces` so the sweep skips channels this domain forbids
        // (those fail `iw set channel` with -22 and waste a dwell). An empty set
        // (board where it could not be read) is passed through as "do not
        // restrict" by the acquirer. Beside other groups the radio never leaves
        // its channel: a sweep would take it onto a neighbour's, away from every
        // drone it serves.
        let enabled = if self.fixed_channel {
            Some(BTreeSet::from([self.channel]))
        } else if self.enabled_channels.is_empty() {
            None
        } else {
            Some(self.enabled_channels.clone())
        };
        let acquirer = ChannelAcquirer::new(
            &self.interface,
            &self.config.band,
            Arc::new(counter),
            setter,
            crate::acquire::DWELL_SECONDS,
            crate::acquire::MAX_SWEEP_ROUNDS,
            enabled,
        );
        ValidPacketWatchdog::new(
            &self.interface,
            self.channel,
            self.config.rendezvous_channel(), // immutable home
            clock,
            rx,
            presence,
            hint,
            acquirer,
        )
    }
}

/// The production locked-channel hint sink (atomic single-int tmpfs write).
pub fn default_hint() -> Arc<dyn LockedChannelHint> {
    Arc::new(FileLockedChannelHint)
}

/// A sink that keeps nothing, for a group that never leaves its channel.
pub fn no_hint() -> Arc<dyn LockedChannelHint> {
    struct Nothing;
    impl LockedChannelHint for Nothing {
        fn persist(&self, _channel: u8) {}
    }
    Arc::new(Nothing)
}

#[cfg(test)]
mod tests;
