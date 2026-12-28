//! Where this drone stands with the ground station it joins over a hotspot
//! (`fleetJoin` on `/api/status/full`). The agent leaves it out on a node with
//! neither a join file nor a fleet.

use ados_protocol::fleet_join::JoinState;
use serde::Deserialize;
use serde_json::Value;

use super::base_alerts::Level;
use super::Dashboard;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetJoin {
    pub state: JoinState,
    /// What it waits for or why it was refused, in the agent's words.
    pub reason: Option<String>,
    pub slot: Option<u8>,
    pub gs_device_id: Option<String>,
}

impl FleetJoin {
    /// The state, then what an operator needs next: the slot once joined, and
    /// the reason whenever there is one.
    pub fn text(&self) -> String {
        let station = self.gs_device_id.as_deref();
        let mut parts = vec![match (self.state, station) {
            (JoinState::Joined, Some(gs)) => format!("joined {gs}"),
            (JoinState::Joined, None) => "joined".into(),
            (JoinState::Joining, Some(gs)) => format!("joining {gs}"),
            (JoinState::Joining, None) => "joining".into(),
            // A drone can turn a join down itself, so nobody is named for it.
            (JoinState::Refused, Some(gs)) => format!("refused · {gs}"),
            (JoinState::Refused, None) => "refused".into(),
        }];
        if let (JoinState::Joined, Some(slot)) = (self.state, self.slot) {
            parts.push(format!("slot {slot}"));
        }
        parts.extend(self.reason.clone());
        parts.join(" · ")
    }

    /// How much it asks of the operator; `None` when all is well.
    pub fn level(&self) -> Option<Level> {
        match (self.state, &self.reason) {
            (JoinState::Refused, _) => Some(Level::Warning),
            (JoinState::Joining, _) | (JoinState::Joined, Some(_)) => Some(Level::Advisory),
            (JoinState::Joined, None) => None,
        }
    }
}

impl Dashboard {
    /// Merge the hotspot join from `/api/status/full`.
    pub fn merge_fleet_join(&mut self, full: &Value) {
        self.fleet_join = full
            .get("fleetJoin")
            .and_then(|v| FleetJoin::deserialize(v).ok());
    }
}
