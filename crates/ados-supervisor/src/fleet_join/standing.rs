//! Where the join stands, as an operator is told it.

use ados_protocol::fleet_join::{FleetMembership, JoinFile, JoinState};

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
