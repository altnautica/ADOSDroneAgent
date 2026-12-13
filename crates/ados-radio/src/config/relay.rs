//! The airborne relay (`video.wfb.role: relay`, settings under
//! `video.wfb.relay`): a drone that carries another drone's link instead of
//! its own, forwarding its frames between an upstream and a downstream
//! channel.

use serde::{Deserialize, Serialize};

/// `video.wfb.role` value of a drone carrying its own link.
pub const ROLE_ENDPOINT: &str = "endpoint";
/// `video.wfb.role` value of an airborne relay.
pub const ROLE_RELAY: &str = "relay";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RelayConfig {
    /// Fleet slot of the drone whose link is relayed (this drone's fleet).
    #[serde(default = "default_upstream_slot")]
    pub upstream_slot: u8,
    /// The adapter facing the upstream drone: a USB path, or `auto`.
    #[serde(default = "default_auto")]
    pub upstream_adapter: String,
    /// The upstream drone's link channel.
    #[serde(default = "default_upstream_channel")]
    pub upstream_channel: u8,
    /// The adapter facing the ground: a USB path, or `auto` (the first free
    /// adapter after the upstream one; the upstream adapter itself when it is
    /// the only one, which then repeats on the upstream channel).
    #[serde(default = "default_auto")]
    pub downstream_adapter: String,
    /// The ground's channel.
    #[serde(default = "default_downstream_channel")]
    pub downstream_channel: u8,
    /// MCS of the re-injected frames (20 MHz, no LDPC or STBC).
    #[serde(default = "default_mcs")]
    pub mcs: u8,
}

fn default_upstream_slot() -> u8 {
    1
}
fn default_auto() -> String {
    "auto".to_owned()
}
fn default_upstream_channel() -> u8 {
    149
}
fn default_downstream_channel() -> u8 {
    161
}
fn default_mcs() -> u8 {
    1
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            upstream_slot: default_upstream_slot(),
            upstream_adapter: default_auto(),
            upstream_channel: default_upstream_channel(),
            downstream_adapter: default_auto(),
            downstream_channel: default_downstream_channel(),
            mcs: default_mcs(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_take_the_defaults() {
        let cfg: RelayConfig = serde_norway::from_str("upstream_slot: 3\n").unwrap();
        assert_eq!(
            cfg,
            RelayConfig {
                upstream_slot: 3,
                ..RelayConfig::default()
            }
        );
    }
}
