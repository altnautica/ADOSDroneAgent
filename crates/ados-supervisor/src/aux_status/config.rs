//! The config slice the auxiliary-lane status producer reads: the `video.wfb`
//! cadence and gate, and the node identity it states.

use std::path::Path;

use serde::Deserialize;

/// Floor on either auxiliary-lane cadence, in seconds.
///
/// A misconfigured `0` (or a negative) would otherwise spin the producer as fast
/// as the scheduler allows and flood a lane shared with video and MAVLink. The
/// floor is applied when the interval is read, so no config value can turn the
/// status producer into a busy loop.
pub const AUX_MIN_INTERVAL_S: f64 = 0.2;

/// The `video.wfb` fields the producer reads. Every other wfb field is ignored.
/// The schema supplies the defaults (status on, 1 s status, 10 s identity).
#[derive(Debug, Clone, Deserialize)]
pub struct WfbAux {
    /// Whether this node publishes its status and identity on the auxiliary
    /// lane so a ground station can describe it.
    pub aux_status_enabled: bool,
    /// Seconds between status snapshots. Clamped by [`AUX_MIN_INTERVAL_S`].
    pub aux_status_interval_s: f64,
    /// Seconds between identity frames. Clamped by [`AUX_MIN_INTERVAL_S`].
    pub aux_identity_interval_s: f64,
}

impl Default for WfbAux {
    /// The schema defaults, so a hand-built value is as safe as a loaded one.
    fn default() -> Self {
        Self {
            aux_status_enabled: true,
            aux_status_interval_s: 1.0,
            aux_identity_interval_s: 10.0,
        }
    }
}

impl WfbAux {
    /// The status cadence, floored so no config value can spin the producer.
    pub fn status_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.aux_status_interval_s.max(AUX_MIN_INTERVAL_S))
    }

    /// The identity cadence, floored on the same basis.
    pub fn identity_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.aux_identity_interval_s.max(AUX_MIN_INTERVAL_S))
    }
}

#[derive(Debug, Deserialize)]
struct AgentSlice {
    device_id: String,
    name: String,
    profile: String,
}

/// Everything the producer needs, resolved once at start.
#[derive(Debug, Clone)]
pub struct AuxStatusConfig {
    pub wfb: WfbAux,
    /// The node's one identity (device-id file, then environment, then config).
    pub device_id: String,
    pub name: String,
    /// The profile in wire form (`drone` | `ground-station` | ...).
    pub wire_profile: String,
}

impl AuxStatusConfig {
    /// Resolve from the agent's config file and profile marker.
    pub fn load() -> Result<Self, String> {
        Self::load_from(
            &ados_protocol::paths::config_path(),
            &ados_config::profile_conf_path(),
        )
    }

    /// [`load`](Self::load) from explicit paths.
    pub fn load_from(config_yaml: &Path, profile_conf: &Path) -> Result<Self, String> {
        let wfb: WfbAux = ados_config::schema::load_slice(config_yaml, "/video/wfb")?;
        let agent: AgentSlice = ados_config::schema::load_slice(config_yaml, "/agent")?;
        Ok(Self {
            wfb,
            device_id: ados_protocol::identity::device_id(Some(&agent.device_id)),
            name: agent.name,
            wire_profile: ados_config::resolve_profile(Some(&agent.profile), profile_conf),
        })
    }
}
