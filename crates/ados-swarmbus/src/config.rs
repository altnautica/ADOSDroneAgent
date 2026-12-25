//! The swarm bus service's runtime configuration.
//!
//! Three facts matter and all three already exist: whether this node is a ground
//! station decides whether it transmits or only listens, and
//! `video.wfb.{fleet_id, fleet_slot}` are the fleet addressing the radio plane
//! already uses. Nothing new is invented here — the swarm bus rides the fleet
//! identity that `link_id` is already built from, so a node cannot be addressed
//! differently on the two planes.
//!
//! The ground-station decision is the radio plane's own resolver
//! ([`ground_station_from_config_text`]), `profile.conf` fallback included, so a
//! ground station whose `agent.profile` is `auto` is a ground station on both
//! planes. The defaults come from [`ados_link_model::config::WfbConfig::default`]
//! rather than being restated. `WfbConfig::load_from` is deliberately NOT called:
//! it publishes the *radio* service's config-status sidecar, and a second writer
//! would clobber it.

use std::path::Path;

use ados_link_model::config::{
    fleet_identity_error, ground_station_from_config_text, FleetIdentityError, WfbConfig,
};
use serde::Deserialize;

/// The runtime directory the IPC sockets live under.
fn default_socket_dir() -> String {
    ados_protocol::paths::run_dir()
        .to_string_lossy()
        .into_owned()
}

/// The resolved configuration the daemon runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmBusConfig {
    /// Whether the agent profile resolves to a ground station (config value,
    /// then `profile.conf`).
    pub ground_station: bool,
    /// The operator's monitor-interface pin (`video.wfb.interface`). Usually empty,
    /// in which case the live selection is read from the radio sidecar; see
    /// [`crate::service`].
    pub interface: String,
    /// The fleet every node on this bus shares.
    pub fleet_id: u16,
    /// This node's slot: 0 on a ground station, 1..=24 on a drone.
    pub fleet_slot: u8,
    /// Where the IPC sockets live.
    pub socket_dir: String,
    /// Where the replay window persists across restarts.
    pub replay_state_path: String,
    /// Where the fleet orders persist across restarts.
    pub orders_state_path: String,
}

impl Default for SwarmBusConfig {
    fn default() -> Self {
        let wfb = WfbConfig::default();
        Self {
            ground_station: false,
            interface: wfb.interface,
            fleet_id: wfb.fleet_id,
            fleet_slot: wfb.fleet_slot,
            socket_dir: default_socket_dir(),
            replay_state_path: crate::neighbors::REPLAY_STATE_PATH.to_string(),
            orders_state_path: crate::orders::ORDERS_STATE_PATH.to_string(),
        }
    }
}

/// The `video.wfb` fields this service reads. Every one is `Option` so an absent
/// key falls back to [`WfbConfig::default`] rather than to a second hand-written
/// default that could drift from the radio plane's.
#[derive(Debug, Default, Deserialize)]
struct RawWfb {
    #[serde(default)]
    interface: Option<String>,
    #[serde(default)]
    fleet_id: Option<u16>,
    #[serde(default)]
    fleet_slot: Option<u8>,
}

#[derive(Debug, Default, Deserialize)]
struct RawVideo {
    #[serde(default)]
    wfb: RawWfb,
}

#[derive(Debug, Default, Deserialize)]
struct RawConfig {
    #[serde(default)]
    video: RawVideo,
}

/// The startup verdict on a node's fleet identity (see
/// [`SwarmBusConfig::startup`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Startup {
    /// The identity is usable: run the bus.
    Run,
    /// No fleet slot has been assigned yet. Nothing to run: exit cleanly and
    /// start again once the agent config changes.
    Unprovisioned(FleetIdentityError),
    /// The identity is wrong. Refuse to radiate and fail the unit.
    Refuse(FleetIdentityError),
}

impl SwarmBusConfig {
    /// Load from the agent config file and the profile sentinel. A missing config
    /// yields defaults (the profile still resolves from `profile_conf`); a parse
    /// error is logged loudly and then yields defaults, so the reason a fleet id
    /// looks wrong is in the journal rather than invisible.
    pub fn load_from(path: &Path, profile_conf: &Path) -> Self {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        Self::from_yaml(&text, profile_conf)
    }

    /// Parse from YAML text, resolving the profile against `profile_conf`. Split
    /// out from [`Self::load_from`] so the resolution rules are testable without
    /// the canonical paths.
    pub fn from_yaml(text: &str, profile_conf: &Path) -> Self {
        let raw: RawConfig = match serde_norway::from_str(text) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "swarmbus config parse failed; falling back to defaults"
                );
                RawConfig::default()
            }
        };
        let d = Self::default();
        Self {
            ground_station: ground_station_from_config_text(Some(text), profile_conf),
            interface: raw.video.wfb.interface.unwrap_or(d.interface),
            fleet_id: raw.video.wfb.fleet_id.unwrap_or(d.fleet_id),
            fleet_slot: raw.video.wfb.fleet_slot.unwrap_or(d.fleet_slot),
            socket_dir: d.socket_dir,
            replay_state_path: d.replay_state_path,
            orders_state_path: d.orders_state_path,
        }
    }

    /// Whether this node is a ground station: a listener that never emits a beacon
    /// because it is not an aircraft.
    pub fn is_ground_station(&self) -> bool {
        self.ground_station
    }

    /// Validate the fleet identity, reusing the radio plane's validator so both
    /// planes reject the same configurations for the same reasons.
    ///
    /// A drone with a bad identity must not radiate at all: a duplicate slot
    /// thrashes the wfb-ng FEC decoder about once a second, which presents as
    /// unexplained link loss rather than as an obvious configuration error.
    pub fn identity_error(&self) -> Option<FleetIdentityError> {
        fleet_identity_error(self.fleet_id, self.fleet_slot, self.is_ground_station())
    }

    /// What the bus does with this node's fleet identity at startup.
    ///
    /// A drone that has not been given a slot (it still holds the ground
    /// station's slot 0, the value every fresh install boots with) or that sits
    /// in the reserved unprovisioned fleet has nothing to run yet: it must not
    /// radiate, and it is not broken either. Every other identity error is a
    /// misprovisioned node and is refused loudly.
    pub fn startup(&self) -> Startup {
        match self.identity_error() {
            None => Startup::Run,
            Some(
                e @ (FleetIdentityError::DroneWithoutSlot | FleetIdentityError::UnprovisionedFleet),
            ) => Startup::Unprovisioned(e),
            Some(e) => Startup::Refuse(e),
        }
    }

    /// The swarm neighbour-table broadcast socket this service binds.
    pub fn swarm_socket_path(&self) -> String {
        format!("{}/swarm.sock", self.socket_dir.trim_end_matches('/'))
    }

    /// The socket this service takes fleet orders on.
    pub fn command_socket_path(&self) -> String {
        format!("{}/swarm-cmd.sock", self.socket_dir.trim_end_matches('/'))
    }

    /// The flight-controller state socket the own-beacon body is filled from.
    pub fn state_socket_path(&self) -> String {
        format!("{}/state.sock", self.socket_dir.trim_end_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_link_model::config::{FLEET_MAX_SLOTS, SLOT_GROUND};

    /// Parse with no profile sentinel on disk, so only the config text decides.
    fn parse(text: &str) -> SwarmBusConfig {
        SwarmBusConfig::from_yaml(text, Path::new("/nonexistent/ados/profile.conf"))
    }

    #[test]
    fn the_defaults_are_the_radio_planes_defaults_not_a_second_copy() {
        let wfb = WfbConfig::default();
        let c = SwarmBusConfig::default();
        assert_eq!(c.fleet_id, wfb.fleet_id);
        assert_eq!(c.fleet_slot, wfb.fleet_slot);
        assert_eq!(c.interface, wfb.interface);
        // And those are the documented values.
        assert_eq!(c.fleet_id, 1);
        assert_eq!(c.fleet_slot, SLOT_GROUND);
    }

    #[test]
    fn the_fleet_block_is_read_from_the_video_wfb_keys() {
        let c = parse(
            "agent:\n  profile: drone\n  device_id: ados-abc123\nvideo:\n  wfb:\n    interface: wlan1\n    fleet_id: 7\n    fleet_slot: 3\n",
        );
        assert!(!c.ground_station);
        assert_eq!(c.interface, "wlan1");
        assert_eq!(c.fleet_id, 7);
        assert_eq!(c.fleet_slot, 3);
        assert!(!c.is_ground_station());
        assert_eq!(c.identity_error(), None);
    }

    /// A partially-specified block must take the radio plane's default for the
    /// keys it omits, not zero — `fleet_id: 0` is the reserved unprovisioned value
    /// and would fail validation on a config that never mentioned it.
    #[test]
    fn an_absent_key_falls_back_to_the_default_rather_than_zero() {
        let c = parse("video:\n  wfb:\n    fleet_slot: 5\n");
        assert_eq!(c.fleet_id, 1, "an unmentioned fleet id is not 0");
        assert_eq!(c.fleet_slot, 5);
        // Entirely empty and entirely absent both give the defaults.
        assert_eq!(parse(""), SwarmBusConfig::default());
        assert_eq!(parse("agent: {}\n").fleet_id, 1);
    }

    #[test]
    fn a_ground_station_profile_is_recognised_and_other_values_are_not() {
        for gs_value in ["ground_station", "ground-station"] {
            let gs = parse(&format!("agent:\n  profile: {gs_value}\n"));
            assert!(gs.is_ground_station(), "{gs_value} is a ground station");
            assert_eq!(gs.fleet_slot, SLOT_GROUND);
            assert_eq!(gs.identity_error(), None);
        }
        for other in ["drone", "auto", "workstation", "compute"] {
            let c = parse(&format!("agent:\n  profile: {other}\n"));
            assert!(!c.is_ground_station(), "{other} is not a ground station");
        }
        assert!(!parse("").is_ground_station());
    }

    /// `auto`, an empty value or an absent key defers to `profile.conf`, the same
    /// way the radio plane decides. A ground station left on `auto` must come up
    /// as a listener on slot 0, not as a drone refused for having no slot.
    #[test]
    fn an_auto_profile_resolves_through_the_profile_sentinel() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("profile.conf");
        std::fs::write(&conf, "profile: ground_station\n").unwrap();
        for text in ["agent:\n  profile: auto\n", "agent:\n  profile: ''\n", ""] {
            let c = SwarmBusConfig::from_yaml(text, &conf);
            assert!(c.is_ground_station(), "{text:?} defers to profile.conf");
            assert_eq!(c.identity_error(), None, "{text:?}");
        }
        // An explicit drone value is not overridden by the sentinel.
        let c = SwarmBusConfig::from_yaml("agent:\n  profile: drone\n", &conf);
        assert!(!c.is_ground_station());

        // And load_from reads both files.
        let cfg = dir.path().join("config.yaml");
        std::fs::write(&cfg, "agent:\n  profile: auto\n").unwrap();
        assert!(SwarmBusConfig::load_from(&cfg, &conf).is_ground_station());
        std::fs::write(&conf, "profile=drone\n").unwrap();
        assert!(!SwarmBusConfig::load_from(&cfg, &conf).is_ground_station());
    }

    /// The identity gate is what stops a misprovisioned drone radiating. Each case
    /// is a real misconfiguration the radio plane also rejects.
    #[test]
    fn a_misprovisioned_identity_is_rejected_with_the_radio_planes_reasons() {
        // A drone left on the ground station's slot 0 — the default a fresh box
        // boots with. It must never radiate on it.
        let c = parse("agent:\n  profile: drone\n");
        assert_eq!(
            c.identity_error(),
            Some(FleetIdentityError::DroneWithoutSlot)
        );

        // The reserved unprovisioned fleet.
        let c =
            parse("agent:\n  profile: drone\nvideo:\n  wfb:\n    fleet_id: 0\n    fleet_slot: 2\n");
        assert_eq!(
            c.identity_error(),
            Some(FleetIdentityError::UnprovisionedFleet)
        );

        // A slot past the fleet maximum.
        let c = parse(&format!(
            "agent:\n  profile: drone\nvideo:\n  wfb:\n    fleet_slot: {}\n",
            FLEET_MAX_SLOTS + 1
        ));
        assert_eq!(
            c.identity_error(),
            Some(FleetIdentityError::SlotOutOfRange(FLEET_MAX_SLOTS + 1))
        );

        // A ground station carrying a drone slot.
        let c = parse("agent:\n  profile: ground_station\nvideo:\n  wfb:\n    fleet_slot: 4\n");
        assert_eq!(
            c.identity_error(),
            Some(FleetIdentityError::GroundWithDroneSlot(4))
        );

        // And the boundary is inclusive on the legal side.
        let c = parse(&format!(
            "agent:\n  profile: drone\nvideo:\n  wfb:\n    fleet_slot: {FLEET_MAX_SLOTS}\n"
        ));
        assert_eq!(c.identity_error(), None);
    }

    /// An unassigned drone has nothing to run and idles cleanly; a wrong identity
    /// is refused. Exiting non-zero on the first used to make systemd and the
    /// supervisor restart the bus every few seconds on every default install.
    #[test]
    fn an_unassigned_drone_idles_and_a_wrong_identity_is_refused() {
        // The default drone install: no slot written yet.
        assert_eq!(
            parse("agent:\n  profile: drone\n").startup(),
            Startup::Unprovisioned(FleetIdentityError::DroneWithoutSlot)
        );
        // The reserved unprovisioned fleet.
        assert_eq!(
            parse("agent:\n  profile: drone\nvideo:\n  wfb:\n    fleet_id: 0\n    fleet_slot: 2\n")
                .startup(),
            Startup::Unprovisioned(FleetIdentityError::UnprovisionedFleet)
        );
        // Misprovisioned: refused, so the unit fails and is retried.
        assert_eq!(
            parse(&format!(
                "agent:\n  profile: drone\nvideo:\n  wfb:\n    fleet_slot: {}\n",
                FLEET_MAX_SLOTS + 1
            ))
            .startup(),
            Startup::Refuse(FleetIdentityError::SlotOutOfRange(FLEET_MAX_SLOTS + 1))
        );
        assert_eq!(
            parse("agent:\n  profile: ground_station\nvideo:\n  wfb:\n    fleet_slot: 4\n")
                .startup(),
            Startup::Refuse(FleetIdentityError::GroundWithDroneSlot(4))
        );
        // Assigned drone and ground station both run.
        assert_eq!(
            parse("agent:\n  profile: drone\nvideo:\n  wfb:\n    fleet_slot: 3\n").startup(),
            Startup::Run
        );
        assert_eq!(
            parse("agent:\n  profile: ground_station\n").startup(),
            Startup::Run
        );
    }

    /// A malformed config must not take the fleet id with it: the parse error is
    /// logged and the defaults stand, so the bus still runs on fleet 1.
    #[test]
    fn a_malformed_config_degrades_to_defaults_rather_than_to_zero() {
        let c = parse("video:\n  wfb:\n    fleet_id: not-a-number\n");
        assert_eq!(c, SwarmBusConfig::default());
        assert_eq!(c.fleet_id, 1);
    }

    #[test]
    fn socket_paths_resolve_under_the_run_directory_without_doubling_the_slash() {
        let rooted = |dir: &str| SwarmBusConfig {
            socket_dir: dir.to_string(),
            ..SwarmBusConfig::default()
        };
        // A trailing slash must not double up in the join.
        let c = rooted("/run/ados/");
        assert_eq!(c.swarm_socket_path(), "/run/ados/swarm.sock");
        assert_eq!(c.state_socket_path(), "/run/ados/state.sock");
        let c = rooted("/tmp/rig");
        assert_eq!(c.swarm_socket_path(), "/tmp/rig/swarm.sock");
        assert_eq!(c.state_socket_path(), "/tmp/rig/state.sock");
    }
}
