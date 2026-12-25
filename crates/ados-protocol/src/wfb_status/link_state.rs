//! The link-state vocabulary of the WFB radio, shared by both writers of the
//! `wfb-stats` sidecar (drone and ground station) and by every reader.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The state of a node's WFB link: the `state` / `link_state` string of the
/// `wfb-stats` sidecar and the `state` of the status radio block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "RadioLinkState"))]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    // Plain `//` comments on purpose: a doc comment on a variant turns the
    // schema's string enum into a union of described constants.
    //
    // No radio has reported anything.
    Absent,
    // The radio service runs without a link.
    Disconnected,
    // The drone holds no transmit key.
    Unpaired,
    // Waiting for a peer to pair with.
    AutoPairing,
    // A bind session is in flight.
    Binding,
    // Bringing the transmitter up.
    Connecting,
    // The ground receiver runs and decodes nothing.
    Searching,
    // Frames are getting through: a return signal was heard (drone), or video
    // packets decode (ground station).
    Connected,
    // A measured link too weak or too lossy to rely on.
    Degraded,
    // Transmitting with no confirmed reception.
    RfUnverified,
    // The ground station holds no receive key.
    BlockedUnpaired,
    // The adapter cannot inject in monitor mode.
    NoInjection,
    // The regulatory domain in force does not permit the channel.
    RegBlocked,
    // No usable adapter was found.
    NoAdapter,
    // The radio service stopped updating its report.
    Stale,
}

impl LinkState {
    /// Every state, in declaration order.
    pub const ALL: [LinkState; 15] = [
        LinkState::Absent,
        LinkState::Disconnected,
        LinkState::Unpaired,
        LinkState::AutoPairing,
        LinkState::Binding,
        LinkState::Connecting,
        LinkState::Searching,
        LinkState::Connected,
        LinkState::Degraded,
        LinkState::RfUnverified,
        LinkState::BlockedUnpaired,
        LinkState::NoInjection,
        LinkState::RegBlocked,
        LinkState::NoAdapter,
        LinkState::Stale,
    ];

    /// The wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            LinkState::Absent => "absent",
            LinkState::Disconnected => "disconnected",
            LinkState::Unpaired => "unpaired",
            LinkState::AutoPairing => "auto_pairing",
            LinkState::Binding => "binding",
            LinkState::Connecting => "connecting",
            LinkState::Searching => "searching",
            LinkState::Connected => "connected",
            LinkState::Degraded => "degraded",
            LinkState::RfUnverified => "rf_unverified",
            LinkState::BlockedUnpaired => "blocked_unpaired",
            LinkState::NoInjection => "no_injection",
            LinkState::RegBlocked => "reg_blocked",
            LinkState::NoAdapter => "no_adapter",
            LinkState::Stale => "stale",
        }
    }

    /// The state a wire string names, or `None` for a string this build does
    /// not know.
    pub fn from_wire(s: &str) -> Option<LinkState> {
        LinkState::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// Whether the link is locked: a usable, connected link.
    pub const fn is_locked(self) -> bool {
        matches!(self, LinkState::Connected)
    }

    /// The `state` of a status body, or `None` when it names no known state.
    pub fn of(status: &Map<String, Value>) -> Option<LinkState> {
        LinkState::from_wire(status.get("state")?.as_str()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_string_and_the_serde_name_agree_for_every_state() {
        for state in LinkState::ALL {
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                Value::from(state.as_str())
            );
            assert_eq!(LinkState::from_wire(state.as_str()), Some(state));
        }
        assert_eq!(LinkState::from_wire("active"), None);
    }

    #[test]
    fn only_a_connected_link_is_locked() {
        for state in LinkState::ALL {
            assert_eq!(state.is_locked(), state == LinkState::Connected);
        }
    }
}
