//! Where the join stands, as an operator is told it.

use std::net::Ipv4Addr;

use ados_protocol::fleet_join::{
    FleetMembership, JoinFile, JoinState, JoinStatus, JOIN_STATUS_VERSION,
};
use ados_protocol::pairing_posture::is_hotspot_addr;

use super::{files, unix_now, Joiner};

/// What the operator is told while nobody answers at the ground station's
/// address `addr`. A router may give the ground station another one, which its
/// own hotspot never does.
pub(super) fn no_answer(addr: Ipv4Addr) -> String {
    if is_hotspot_addr(addr) {
        return "The ground station does not answer yet.".into();
    }
    format!(
        "No answer from the ground station at {addr}. If it has another address now, reserve {addr} for it in the router, or copy a new join file to the drone."
    )
}

/// Where the join stands, before it is stamped and published.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Standing {
    pub(super) state: JoinState,
    pub(super) reason: Option<String>,
    pub(super) slot: Option<u8>,
    pub(super) gs_device_id: Option<String>,
    pub(super) ssid: Option<String>,
}

impl Standing {
    pub(super) fn of_file(file: &JoinFile, state: JoinState, reason: impl Into<String>) -> Self {
        Self {
            state,
            reason: Some(reason.into()),
            slot: None,
            gs_device_id: Some(file.gs_device_id.clone()),
            ssid: Some(file.ssid.clone()),
        }
    }

    pub(super) fn of_member(
        member: &FleetMembership,
        state: JoinState,
        reason: Option<String>,
    ) -> Self {
        Self {
            state,
            reason,
            slot: Some(member.slot),
            gs_device_id: Some(member.gs_device_id.clone()),
            ssid: Some(member.ssid.clone()),
        }
    }

    pub(super) fn unusable(reason: String) -> Self {
        Self {
            state: JoinState::Refused,
            reason: Some(reason),
            slot: None,
            gs_device_id: None,
            ssid: None,
        }
    }
}

impl<H> Joiner<H> {
    /// Publish where the join stands, and log it when that is new.
    pub(super) fn publish(&mut self, standing: Option<Standing>) -> Option<JoinStatus> {
        if standing != self.last {
            match &standing {
                Some(s) if s.state == JoinState::Refused => tracing::warn!(
                    reason = s.reason.as_deref(),
                    ssid = s.ssid.as_deref(),
                    "fleet_join_refused"
                ),
                Some(s) => tracing::info!(
                    state = ?s.state, reason = s.reason.as_deref(), slot = s.slot,
                    ssid = s.ssid.as_deref(), "fleet_join_state"
                ),
                None => tracing::info!("fleet_join_none"),
            }
            self.last = standing.clone();
        }
        let status = standing.map(|s| JoinStatus {
            version: JOIN_STATUS_VERSION,
            updated_at_unix: unix_now() as u64,
            state: s.state,
            reason: s.reason,
            slot: s.slot,
            gs_device_id: s.gs_device_id,
            ssid: s.ssid,
        });
        files::publish_status(&self.paths.status, status.as_ref());
        status
    }
}
