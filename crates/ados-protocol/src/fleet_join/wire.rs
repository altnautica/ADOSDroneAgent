//! The messages of a join.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

/// What the ground station answers a `GET` of [`super::JOIN_ROUTE`] with: the
/// value the caller's next join has to be sealed under. It is good for one join
/// from the address that asked, for a few seconds.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinChallenge {
    /// [`super::JOIN_FILE_VERSION`].
    pub v: u8,
    pub challenge: String,
}

/// What a drone posts to [`super::JOIN_ROUTE`]: a [`JoinRequest`] only the
/// ground station can read. `ados_link_model::join_seal` makes and opens it.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedJoin {
    /// [`super::JOIN_FILE_VERSION`].
    pub v: u8,
    /// The public half of a key made for this one message, as hex.
    pub eph_pub: String,
    /// 12 bytes, as hex.
    pub nonce: String,
    /// The encrypted request, as base64.
    pub sealed: String,
}

/// The ground station's [`JoinReply`], which only the drone that sent the join
/// can read and only the ground station can have made.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedAnswer {
    /// 12 bytes, as hex.
    pub nonce: String,
    /// The encrypted reply, as base64.
    pub sealed: String,
}

/// What [`SealedAnswer`] holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinReply {
    Admitted(JoinAnswer),
    Refused(JoinRefusal),
}

/// What a drone asks inside a [`SealedJoin`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    pub device_id: String,
    /// What the operator sees this drone as; its hostname.
    pub name: String,
    /// The drone's address on the hotspot. It has to be the one the join comes
    /// from, so nobody can pass the join on from an address of their own.
    pub addr: Ipv4Addr,
    /// The pairing key the drone minted for the ground station, which
    /// proves itself to the drone with it.
    pub api_key: String,
    pub token: String,
    /// The key the ground station holds for this drone, when the drone's
    /// pairing key has changed since it registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_key: Option<String>,
    /// Proof that the drone holds the relay secret a ground station gave it over
    /// the radio (see `ados_link_model::join_seal::relay_proof`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_proof: Option<String>,
}

/// Never prints the key or the token.
impl std::fmt::Debug for JoinRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinRequest")
            .field("device_id", &self.device_id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The answer to a join with no usable token and no matching key.
pub const E_JOIN_TOKEN: &str = "E_JOIN_TOKEN";

/// The answer to a new drone when every fleet slot is taken.
pub const E_FLEET_FULL: &str = "E_FLEET_FULL";

/// The answer to a drone whose device id another connected drone carries.
pub const E_DEVICE_ID_IN_USE: &str = "E_DEVICE_ID_IN_USE";

/// The answer to a drone whose device id is registered and that cannot prove it
/// is that drone.
pub const E_DRONE_REGISTERED: &str = "E_DRONE_REGISTERED";

/// The answer to a drone that proves itself with its relay secret alone while it
/// may be flying.
pub const E_DRONE_IN_FLIGHT: &str = "E_DRONE_IN_FLIGHT";

/// The answer to a drone at an address another connected drone holds.
pub const E_ADDRESS_IN_USE: &str = "E_ADDRESS_IN_USE";

/// The answer to a join that does not open: it was sealed to another station's
/// key, or changed on the way.
pub const E_JOIN_SEAL: &str = "E_JOIN_SEAL";

/// The answer to a join without a live challenge.
pub const E_JOIN_CHALLENGE: &str = "E_JOIN_CHALLENGE";

/// The answer to an address that was refused too often.
pub const E_JOIN_BUSY: &str = "E_JOIN_BUSY";

/// Why a join was refused. It travels unsealed only when the ground station
/// could not open the join.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRefusal {
    /// [`E_JOIN_TOKEN`], [`E_FLEET_FULL`] or another stable code.
    pub error: String,
    /// Why, in words an operator can act on.
    pub detail: String,
}

/// The ground station's answer to an admitted drone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinAnswer {
    /// The fleet slot the drone flies on; its MAVLink system id follows it.
    pub slot: u8,
    /// The hotspot radio the drone should prefer, `null` for any.
    pub bssid: Option<String>,
    /// What the drone's long-range radio needs to join the fleet, `null` while
    /// the ground station holds no fleet key.
    pub radio: Option<JoinRadio>,
}

/// Bytes in a radio key file.
const RADIO_KEY_BYTES: usize = 64;

/// The fleet's radio key and address, as a radio bind would have given them.
/// It travels inside a [`SealedAnswer`], to an admitted drone only.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRadio {
    /// The drone half of the fleet keypair.
    key_b64: String,
    pub fleet_id: u16,
    /// The radio channel this drone is served on. `null` while the ground station
    /// cannot say, or the drone is changing channel: it stays where it is then.
    #[serde(default)]
    pub channel: Option<u8>,
    /// The secret this station's calls over the radio are signed with. It comes
    /// here so that it never has to be offered over the radio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_secret: Option<String>,
}

/// Never prints the key or the secret.
impl std::fmt::Debug for JoinRadio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinRadio")
            .field("fleet_id", &self.fleet_id)
            .field("channel", &self.channel)
            .finish_non_exhaustive()
    }
}

impl JoinRadio {
    pub fn new(key: &[u8; RADIO_KEY_BYTES], fleet_id: u16, channel: Option<u8>) -> Self {
        use base64::Engine;
        Self {
            key_b64: base64::engine::general_purpose::STANDARD.encode(key),
            fleet_id,
            channel,
            relay_secret: None,
        }
    }

    pub fn with_relay_secret(mut self, secret: Option<String>) -> Self {
        self.relay_secret = secret;
        self
    }

    /// The key file's content, `None` when it is not one.
    pub fn key(&self) -> Option<[u8; RADIO_KEY_BYTES]> {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD
            .decode(&self.key_b64)
            .ok()?
            .try_into()
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_key_is_printed() {
        let radio = JoinRadio::new(&[7; RADIO_KEY_BYTES], 9, Some(153));
        assert_eq!(radio.key(), Some([7; RADIO_KEY_BYTES]));
        assert_eq!(
            format!("{radio:?}"),
            "JoinRadio { fleet_id: 9, channel: Some(153), .. }"
        );
        let request = JoinRequest {
            device_id: "drone-0001".into(),
            name: "north".into(),
            addr: Ipv4Addr::new(192, 168, 4, 21),
            api_key: "ados_secret_1".into(),
            token: "ados_secret_2".into(),
            registered_key: Some("ados_secret_3".into()),
            relay_proof: Some("ados_secret_4".into()),
        };
        assert!(!format!("{request:?}").contains("ados_secret"));
    }
}
