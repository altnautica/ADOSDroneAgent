//! Receive-chain process spawns. Every receiver listens on all receiving
//! adapters; the transmitters run on the transmit adapter.
//!
//! N drones need N receivers, not N radios: `wfb_rx` opens a promiscuous,
//! non-exclusive pcap handle and compiles a per-instance kernel BPF on
//! `channel_id` (`vendor/wfb-ng/src/rx.cpp`), so each receiver sees only its own
//! drone's frames. The transmitters are keyed to the ground station's own slot
//! 0 and there is one of each whatever the fleet size: every drone's uplink
//! receiver listens on that `channel_id`, so a command for every drone on the
//! channel is one transmission, not N.

use std::path::Path;

use ados_link_model::config::{link_id, CONTROL_MCS, SLOT_GROUND};
use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use ados_radio::session_epoch::{KeyEpochs, PlaneEpochs};
use tokio::process::ChildStdout;

use crate::groups::AirReader;

use super::args::{
    aux_rx_port, control_rx_port, data_rx_args, gs_aux_rx_args, gs_aux_tx_args, gs_rx_control_args,
    gs_tx_control_args, rx_key_path, video_rx_port, AUX_RADIO_PORT, CONTROL_RADIO_PORT,
    VIDEO_RADIO_PORT,
};
use super::ground_tx::GroundTx;
use super::radio::Program;
use super::WfbRxManager;

/// Spawn one wfb child as its own process group; `log` names the file under the
/// run directory that receives its stderr (emptied at spawn), otherwise stderr
/// is discarded.
pub(crate) fn spawn_wfb(
    program: &str,
    args: &[String],
    stdout: StdoutMode,
    log: Option<&str>,
) -> std::io::Result<GroupChild> {
    let stderr = match log {
        Some(name) => StderrMode::AppendLog(ados_protocol::paths::run_path(name)),
        None => StderrMode::Null,
    };
    GroupChild::spawn(
        program,
        Spec {
            program,
            args,
            stdout,
            stderr,
        },
    )
}

/// [`spawn_wfb`] for one plane program: its leading arguments, then `args`.
pub(crate) fn spawn_program(
    program: Program,
    args: &[String],
    stdout: StdoutMode,
    log: Option<&str>,
) -> std::io::Result<GroupChild> {
    let mut full: Vec<String> = program.lead.iter().map(|s| (*s).to_owned()).collect();
    full.extend_from_slice(args);
    spawn_wfb(program.bin, &full, stdout, log)
}

/// The session epochs of the fleet key every ground plane uses.
pub fn ground_epochs() -> KeyEpochs {
    KeyEpochs::for_key(&rx_key_path())
}

/// Interfaces, key, egress port, link id and epoch floor to receiver options.
type LaneArgs = fn(&[String], &Path, u16, u32, u64) -> Vec<String>;

/// One aux or control receiver: everything needed to start it, and to start it
/// again.
#[derive(Debug, Clone)]
pub struct RxLane {
    radio_port: u8,
    link_id: u32,
    egress_port: u16,
    args: LaneArgs,
    log: String,
}

impl RxLane {
    fn aux(link_id: u32, egress_port: u16, log: String) -> Self {
        Self {
            radio_port: AUX_RADIO_PORT,
            link_id,
            egress_port,
            args: gs_aux_rx_args,
            log,
        }
    }

    fn control(link_id: u32, egress_port: u16, log: String) -> Self {
        Self {
            radio_port: CONTROL_RADIO_PORT,
            link_id,
            egress_port,
            args: gs_rx_control_args,
            log,
        }
    }

    pub(super) fn log(&self) -> &str {
        &self.log
    }
}

impl WfbRxManager {
    /// The aux and control receivers of the drone in `slot`.
    pub(super) fn slot_lanes(&self, slot: u8) -> [RxLane; 2] {
        let drone = link_id(self.config.fleet_id, slot);
        let suffix = &self.log_suffix;
        [
            RxLane::aux(
                drone,
                aux_rx_port(slot),
                format!("wfb-gs-aux-rx-{slot}{suffix}.log"),
            ),
            RxLane::control(
                drone,
                control_rx_port(slot),
                format!("wfb-gs-rx-control-{slot}{suffix}.log"),
            ),
        ]
    }

    /// The receivers for a drone this ground paired but has not yet addressed,
    /// when this ground is off the default fleet: aux (p2) and control (p1)
    /// keyed to `link_id(DEFAULT_FLEET_ID, FIRST_DRONE_SLOT)`. Empty on the
    /// default fleet, whose own first-slot receivers hear it.
    ///
    /// They decode onto their own ports, never slot 1's: a drone waiting there
    /// is not the aircraft registered on this ground's slot 1. The provisional
    /// aux consumer takes only its relay answers and identity from
    /// [`PROVISIONAL_AUX_RX_PORT`] (its MAVLink is never republished), and the
    /// provisional presence listener records its beacon from
    /// [`PROVISIONAL_CONTROL_RX_PORT`] for enrolment without counting it as the
    /// registered drone's presence. No video receiver: nothing watches an
    /// unaddressed drone's video.
    ///
    /// [`PROVISIONAL_AUX_RX_PORT`]: ados_link_model::config::PROVISIONAL_AUX_RX_PORT
    /// [`PROVISIONAL_CONTROL_RX_PORT`]: ados_link_model::config::PROVISIONAL_CONTROL_RX_PORT
    ///
    /// Only the first radio group listens for such a drone: every bind puts it
    /// on that group's channel.
    pub(super) fn provisional_lanes(&self) -> Vec<RxLane> {
        if !self.first_group {
            return Vec::new();
        }
        let Some(links) = super::provisional_links(self.config.fleet_id) else {
            return Vec::new();
        };
        vec![
            RxLane::aux(
                links.drone,
                ados_link_model::config::PROVISIONAL_AUX_RX_PORT,
                "wfb-gs-provisional-aux-rx.log".to_owned(),
            ),
            RxLane::control(
                links.drone,
                ados_link_model::config::PROVISIONAL_CONTROL_RX_PORT,
                "wfb-gs-provisional-rx-control.log".to_owned(),
            ),
        ]
    }

    /// Start one lane's receiver, held to its saved epoch floor. Its stats
    /// stream is read for the epochs and the airtime alone.
    pub(super) fn spawn_lane(&self, lane: &RxLane) -> std::io::Result<GroupChild> {
        let epochs = ground_epochs().plane(lane.link_id, lane.radio_port);
        let args = (lane.args)(
            &self.rx_ifaces,
            &rx_key_path(),
            lane.egress_port,
            lane.link_id,
            epochs.floor(),
        );
        let mut child = spawn_program(
            self.radio.rx_program(),
            &args,
            StdoutMode::Piped,
            Some(&lane.log),
        )?;
        if let Some(out) = child.take_stdout() {
            tokio::spawn(AirReader::new(self.air.clone()).follow(epochs, out));
        }
        Ok(child)
    }

    /// The epochs of the video downlink from the drone in `slot`.
    pub(super) fn video_epochs(&self, slot: u8) -> PlaneEpochs {
        ground_epochs().plane(link_id(self.config.fleet_id, slot), VIDEO_RADIO_PORT)
    }

    /// Start `slot`'s video receiver, with the stats stream its reader drains.
    pub(super) fn spawn_video(&self, slot: u8) -> std::io::Result<(GroupChild, ChildStdout)> {
        let args = data_rx_args(
            &self.rx_ifaces,
            &rx_key_path(),
            video_rx_port(slot),
            link_id(self.config.fleet_id, slot),
            self.video_epochs(slot).floor(),
        );
        let mut child = spawn_program(
            self.radio.rx_program(),
            &args,
            StdoutMode::Piped,
            Some(&format!("wfb-gs-video-rx-{slot}{}.log", self.log_suffix)),
        )?;
        let stdout = child
            .take_stdout()
            .ok_or_else(|| std::io::Error::other("the video receiver has no stats stream"))?;
        Ok((child, stdout))
    }

    /// The fleet's ground transmitters, resolved without starting them: the
    /// generation starts them unless the box stands by for a phone.
    ///
    /// `tx_control` carries HopAck and the presence beacon, `aux_tx` the whole
    /// ground→drone application uplink. Off the default fleet the provisional
    /// aux uplink runs beside them, idle until a delivery is offered. None of
    /// them follows the video's modulation rate: the commands have to outlast
    /// the picture.
    pub fn ground_tx(&self) -> GroundTx {
        let rx_key = rx_key_path();
        let ground = link_id(self.config.fleet_id, SLOT_GROUND);
        let iface = self.interface.as_str();
        let aux = |link: u32, ingress: u16| {
            gs_aux_tx_args(iface, &rx_key, self.config.aux_mcs(), link, ingress)
        };
        GroundTx::new(
            self.radio.tx_program(),
            gs_tx_control_args(iface, &rx_key, CONTROL_MCS, ground, self.control_tx_port),
            aux(ground, self.config.aux_tx_port),
            super::provisional_links(self.config.fleet_id)
                .filter(|_| self.first_group)
                .map(|links| {
                    aux(
                        links.ground,
                        ados_link_model::config::PROVISIONAL_UPLINK_PORT,
                    )
                }),
            ground_epochs(),
        )
        .for_group(self.tx_epoch.clone(), &self.log_suffix)
    }

    /// The standby presence watcher's receiver: `wfb_rx -p 1` on the box's
    /// own ground `link_id`, decoding whichever ground holds the uplink onto
    /// [`crate::uplink::watcher::watch_port`]. Run only while the box's own
    /// transmitters are stopped.
    pub fn spawn_uplink_watcher(&self) -> std::io::Result<GroupChild> {
        self.spawn_lane(&RxLane::control(
            link_id(self.config.fleet_id, SLOT_GROUND),
            crate::uplink::watcher::watch_port(),
            format!("wfb-gs-uplink-watch{}.log", self.log_suffix),
        ))
    }
}
