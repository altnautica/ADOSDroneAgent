//! Ground-side `WfbRxManager`: the receive run loop.
//!
//! Spawns the radio C subprocesses the receive side needs and drives the
//! liveness machinery from chunk 2. The receive half is PER FLEET SLOT: the
//! ground station runs one video / aux / control receiver for every registered
//! drone, all bound to the same interface. That is legal because `wfb_rx` opens
//! a promiscuous, non-exclusive pcap handle and compiles a per-instance kernel
//! BPF on `channel_id` (`vendor/wfb-ng/src/rx.cpp:70,84`), so N drones need N
//! receivers, not N radios. The transmit half is SINGULAR: one control TX and
//! one aux TX keyed to the ground station's own slot 0, which every drone
//! receives, so a fleet-wide command is one transmission rather than N.
//!
//! Per slot S (`link_id(fleet_id, S)`):
//!   - **data RX** `wfb_rx -p 0 -i <link> -c 127.0.0.1 -u <VIDEO_RX_PORT_BASE+S>
//!     -K <rx.key> -l 1000 <iface>` decodes the FEC video stream. Only the
//!     PRIMARY slot's instance pipes stdout: its per-second `PKT`/`RX_ANT`
//!     stats lines drive the link monitor and its liveness anchors the
//!     generation.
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
//! Ground-station transmit, once per fleet (`link_id(fleet_id, 0)`):
//!   - **tx control** `wfb_tx -p 1 -i <link> -u 5810 -K <rx.key> -k 1 -n 2
//!     -B 20 -M <mcs> <iface>` transmits HopAck/Presence back over the air from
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
//! The run loop wires the stats
//! stream into the valid-packet watchdog (its counter/presence/acquirer seams)
//! and the acquirer, writes the ground `wfb-stats.json` sidecar, and runs the
//! stdout-silence zombie watchdog.
//!
//! Module layout:
//! - `args`: the receive-chain arg builders, ports, lifecycle-state strings,
//!   `DEFAULT_REG_DOMAIN`, and the shared rx-key path.
//! - `seams`: the shared counter / channel setters / clock / data-RX handle
//!   that implement the watchdog + acquirer seams, plus the live-channel read.
//! - `stats`: `build_gs_stats` + the reg-blocked sidecar writer.
//! - `adapter_stats`: the per-adapter receive counters and the diversity block.
//! - `loops`: the stdout stats reader + the stdout-silence zombie watchdog.
//! - `prepare`: interface bring-up on every WFB adapter.
//! - `spawn`: the primary chain + per-slot receiver spawns.
//! - `backend`: the radio backend seam the receive loop drives (bring-up,
//!   retune, plane counters, shutdown) over this manager.
//! - this module root: the `WfbRxManager` (config + resolved adapters +
//!   watchdog assembly).
//!
//! Every receiver listens on all receiving adapters at once (`wfb_rx` combines
//! their frames before FEC decode); the transmitters run on the one transmit
//! adapter the role resolver selects.

use std::collections::BTreeSet;
use std::sync::Arc;

use ados_radio::adapter::AdapterPlan;
use ados_radio::config::WfbConfig;
use ados_radio::reg_gate::Posture;

use crate::acquire::{ChannelAcquirer, ChannelSetter};
use crate::presence::GsPresenceCache;
use crate::watchdog::{Clock, FileLockedChannelHint, LockedChannelHint, ValidPacketWatchdog};

pub mod adapter_stats;
pub mod args;
pub mod backend;
pub mod loops;
mod prepare;
pub mod radio;
pub mod seams;
mod spawn;
pub mod stats;

pub use adapter_stats::AdapterStatsTracker;
pub use args::{
    aux_rx_port, control_rx_port, data_rx_args, gs_aux_rx_args, gs_aux_tx_args, gs_rx_control_args,
    gs_tx_control_args, video_rx_port, AUX_TX_PORT, DEFAULT_REG_DOMAIN, RX_HEALTH_POLL_INTERVAL_S,
    STATE_ACTIVE, STATE_BLOCKED_UNPAIRED, STATE_NO_ADAPTER, STATE_NO_INJECTION, STATE_REG_BLOCKED,
    STATE_SEARCHING, TX_CONTROL_PORT,
};
pub use backend::{select_ground_backend, DirectGroundBackend, GroundBackend, GroundPlanes};
pub use loops::{stats_reader_loop, zombie_watchdog};
pub use radio::{GroundRadio, IfaceBringUp, KernelRadio, Program};
pub use seams::{
    DataRxHandle, GroupChannelSetter, IwChannelSetter, RadioGroup, SharedValidCounter, SystemClock,
};
pub(crate) use spawn::spawn_wfb;
pub use spawn::{GroundTx, PrimaryChain, ProvisionalReceivers, SlotReceivers, TxStdout};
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
    let mut slots: Vec<u8> = registry.slots().map(|s| s.slot).collect();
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
pub use ados_radio::config::FIRST_DRONE_SLOT;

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
    use ados_radio::config::{link_id, provisional_fleet, SLOT_GROUND};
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
        }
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
        presence: GsPresenceCache,
        rx: Arc<DataRxHandle>,
        clock: Arc<dyn Clock>,
        setter: Arc<dyn ChannelSetter>,
        hint: Arc<dyn LockedChannelHint>,
    ) -> ValidPacketWatchdog {
        // Feed the regulatory-permitted channel set resolved by
        // `prepare_interfaces` so the sweep skips channels this domain forbids
        // (those fail `iw set channel` with -22 and waste a dwell). An empty set
        // (board where it could not be read) is passed through as "do not
        // restrict" by the acquirer.
        let enabled = if self.enabled_channels.is_empty() {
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
            Arc::new(presence),
            hint,
            acquirer,
        )
    }
}

/// The production locked-channel hint sink (atomic single-int tmpfs write).
pub fn default_hint() -> Arc<dyn LockedChannelHint> {
    Arc::new(FileLockedChannelHint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_enabled_channels_default_empty() {
        // Until prepare_interfaces runs, the permitted set is empty (the acquirer
        // reads empty as "do not restrict").
        let m = WfbRxManager::new(WfbConfig::default());
        assert!(m.enabled_channels().is_empty());
    }

    /// The receiver tunes the channel the regulatory gate verified: a rendezvous
    /// pin wins over the home channel, exactly as on the drone, so both rigs
    /// meet where the gate looked.
    #[test]
    fn the_receiver_tunes_the_rendezvous_channel() {
        let pinned = WfbConfig {
            channel: 149,
            rendezvous_channel: Some(153),
            ..WfbConfig::default()
        };
        assert_eq!(WfbRxManager::new(pinned).channel(), 153);
        let unpinned = WfbConfig {
            channel: 157,
            ..WfbConfig::default()
        };
        assert_eq!(WfbRxManager::new(unpinned).channel(), 157);
    }

    #[test]
    fn an_empty_registry_still_yields_one_receivable_slot() {
        // A freshly-imaged ground station has no registry. Returning the empty
        // set would spawn ZERO receivers and leave the rig structurally deaf
        // with nothing logged as wrong, so it falls back to the slot
        // `FleetRegistry::allocate` issues first — where the first provisioned
        // drone will be.
        let slots = fleet_slots(&crate::fleet::FleetRegistry::default());
        assert_eq!(slots, vec![FIRST_DRONE_SLOT]);

        let mut registry = crate::fleet::FleetRegistry::default();
        assert_eq!(registry.allocate("first-drone"), Some(FIRST_DRONE_SLOT));
    }

    #[test]
    fn registered_slots_drive_the_receive_chain_in_ascending_order() {
        // The lowest registered slot is the PRIMARY (its video RX anchors the
        // generation), so the order is load-bearing, not cosmetic.
        let mut registry = crate::fleet::FleetRegistry::default();
        registry.allocate("drone-a").unwrap();
        registry.allocate("drone-b").unwrap();
        registry.allocate("drone-c").unwrap();
        registry.release("drone-a");
        // Slot 1 is free again, so the survivors are 2 and 3 and the primary
        // stays 2 — never the provisional 1 with nobody registered on it. Slot 1
        // is still heard, after them, for a drone bound with no issued slot.
        assert_eq!(fleet_slots(&registry), vec![2, 3, FIRST_DRONE_SLOT]);
    }

    #[test]
    fn the_provisional_slot_is_heard_beside_any_registry() {
        // An auto-paired drone transmits on the first slot until the registry
        // issues its own. A ground deaf to that slot could never decode its
        // beacon, so it could never enrol it or tell it where to go.
        for drones in 0..4usize {
            let mut registry = crate::fleet::FleetRegistry::default();
            for i in 0..drones {
                registry.allocate(&format!("drone-{i:04}")).unwrap();
            }
            if drones > 0 {
                registry.release("drone-0000");
            }
            let slots = fleet_slots(&registry);
            assert!(slots.contains(&FIRST_DRONE_SLOT), "{drones}: {slots:?}");
            let unique: std::collections::BTreeSet<u8> = slots.iter().copied().collect();
            assert_eq!(unique.len(), slots.len(), "no slot twice: {slots:?}");
        }
        // A registry that holds slot 1 lists it once, as the primary.
        let mut registry = crate::fleet::FleetRegistry::default();
        registry.allocate("drone-a").unwrap();
        registry.allocate("drone-b").unwrap();
        assert_eq!(fleet_slots(&registry), vec![1, 2]);
    }

    #[test]
    fn a_hop_counts_registered_drones_and_an_unregistered_sender() {
        // The provisional listen slot is not an aircraft: a lone registered
        // drone on slot 2 still has its hop followed.
        let mut registry = crate::fleet::FleetRegistry::default();
        registry.allocate("drone-a").unwrap();
        registry.allocate("drone-b").unwrap();
        registry.release("drone-a");
        assert_eq!(hop_fleet_size(&registry, 2), 1);
        // An unissued drone hopping from slot 1 beside it is a second aircraft:
        // following it would strand the registered one.
        assert_eq!(hop_fleet_size(&registry, FIRST_DRONE_SLOT), 2);
        // The lone auto-paired drone of an empty registry is followed.
        let empty = crate::fleet::FleetRegistry::default();
        assert_eq!(hop_fleet_size(&empty, FIRST_DRONE_SLOT), 1);
    }

    #[test]
    fn each_slot_decodes_to_its_own_three_ports() {
        // A shared egress would cross two drones' lanes: N H.264 streams on one
        // port is an undecodable mux, and one aux port would blend two vehicles'
        // MAVLink into one ingest.
        let mut seen = std::collections::BTreeSet::new();
        for slot in 1..=ados_radio::config::FLEET_MAX_SLOTS {
            assert!(seen.insert(video_rx_port(slot)));
            assert!(seen.insert(aux_rx_port(slot)));
            assert!(seen.insert(control_rx_port(slot)));
        }
        assert_eq!(seen.len(), ados_radio::config::FLEET_MAX_SLOTS as usize * 3);
    }

    #[test]
    fn a_ground_off_the_default_fleet_also_serves_the_default_first_slot() {
        use ados_radio::config::{link_id, DEFAULT_FLEET_ID, SLOT_GROUND};
        // On the default fleet its own first slot and uplink are already the
        // addresses an unaddressed drone uses: nothing extra runs.
        assert_eq!(provisional_links(DEFAULT_FLEET_ID), None);
        // On any other fleet the ground receives where that drone transmits
        // and transmits where that drone's uplink receivers listen.
        let links = provisional_links(7).expect("fleet 7 serves the default fleet too");
        assert_eq!(links.drone, link_id(DEFAULT_FLEET_ID, FIRST_DRONE_SLOT));
        assert_eq!(links.ground, link_id(DEFAULT_FLEET_ID, SLOT_GROUND));
        assert_ne!(links.drone, link_id(7, FIRST_DRONE_SLOT));
        assert_ne!(links.ground, link_id(7, SLOT_GROUND));
        // Its frames decode onto ports of their own, never a slot's.
        for slot in 0..=ados_radio::config::FLEET_MAX_SLOTS {
            for port in [
                video_rx_port(slot),
                aux_rx_port(slot),
                control_rx_port(slot),
            ] {
                assert_ne!(port, ados_radio::config::PROVISIONAL_AUX_RX_PORT);
                assert_ne!(port, ados_radio::config::PROVISIONAL_CONTROL_RX_PORT);
            }
        }
    }
}
