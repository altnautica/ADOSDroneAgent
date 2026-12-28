//! Offering a drone its relay secret over a radio the whole fleet hears.
//!
//! Every drone of a fleet decodes what its ground station sends, so the secret
//! is sealed to a key the drone names first. That closes it to listeners. The
//! drone's answer carries nothing but the shared radio key to show who sent it,
//! so a fleet member that transmits in the drone's name at that moment can still
//! have a secret sealed to itself; the drone then never gets one, which shows.

use ados_protocol::fleet_join::public_key;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::sealed::{open_from_peer, seal_to_peer, KeyPair, SealError, SealedToPeer};

const LABEL: &[u8] = b"ados-relay-secret/1\0";

/// What a drone says about its relay secret. A drone that holds one answers
/// only a request signed with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SecretStanding {
    /// Whether it holds one.
    pub held: bool,
    /// The public key to seal one to, as hex.
    pub key: String,
}

/// A relay secret only the drone that named the key can read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SealedSecret {
    /// The public half of a key made for this one message, as hex.
    pub eph_pub: String,
    /// 12 bytes, as hex.
    pub nonce: String,
    /// The encrypted secret, as base64.
    pub sealed: String,
}

fn context(device_id: &str) -> Vec<u8> {
    [LABEL, device_id.as_bytes()].concat()
}

/// Seal `secret` for the drone `device_id`, which named `key`.
pub fn seal(key: &str, device_id: &str, secret: &str) -> Result<SealedSecret, SealError> {
    let key = public_key(key).ok_or(SealError::BadPublicKey)?;
    let made = seal_to_peer(&key, &context(device_id), secret.as_bytes())?;
    Ok(made.into())
}

impl From<SealedToPeer> for SealedSecret {
    fn from(made: SealedToPeer) -> Self {
        Self {
            eph_pub: hex::encode(made.eph_pub),
            nonce: hex::encode(made.nonce),
            sealed: BASE64.encode(made.ciphertext),
        }
    }
}

/// The secret in `offer`, on the drone `device_id` that named `key`.
pub fn open(key: &KeyPair, device_id: &str, offer: &SealedSecret) -> Result<String, SealError> {
    let failed = SealError::OpenFailed;
    let eph_pub = public_key(&offer.eph_pub).ok_or(SealError::BadPublicKey)?;
    let nonce = hex::decode(&offer.nonce).map_err(|_| failed)?;
    let sealed = BASE64.decode(&offer.sealed).map_err(|_| failed)?;
    let secret = open_from_peer(
        &key.secret.to_bytes(),
        &eph_pub,
        &nonce,
        &sealed,
        &context(device_id),
    )?;
    String::from_utf8(secret).map_err(|_| failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sealed::{generate_keypair, seal_to_peer_with};

    #[test]
    fn only_the_drone_that_named_the_key_reads_the_secret() {
        let (drone, listener) = (generate_keypair(), generate_keypair());
        let secret = "5f".repeat(32);
        let offer = seal(&hex::encode(drone.public), "drone-0001", &secret).unwrap();
        assert_eq!(open(&drone, "drone-0001", &offer), Ok(secret.clone()));
        assert!(open(&listener, "drone-0001", &offer).is_err());
        assert!(open(&drone, "drone-0002", &offer).is_err());
        assert!(!serde_json::to_string(&offer).unwrap().contains(&secret));
    }

    /// The `offer_*` vectors the Android app pins (`ground-vectors/aux-lane.txt`
    /// of its radio module): its radio offers drones their secret as well, so a
    /// change of a byte here has to be made there too.
    #[test]
    fn the_offer_matches_the_vectors_the_app_pins() {
        const DRONE_PUBLIC: &str =
            "07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c";
        const CONTEXT: &str = "61646f732d72656c61792d7365637265742f310064726f6e652d30303031";
        const OFFER: &str = r#"{"eph_pub":"64b101b1d0be5a8704bd078f9895001fc03e8e9f9522f188dd128d9846d48466","nonce":"a0a1a2a3a4a5a6a7a8a9aaab","sealed":"bJDdh895bDwGpDeagz0uULu31b6CtgkQbX6g32lN7FppcPNKopv8T7wbW2CHKBvP+v0nOeyqi5s8seF58V4QXAXAk29tZgFtbcGAELe+9as="}"#;
        let secret = "0123456789abcdef".repeat(4);
        let drone_secret: [u8; 32] = std::array::from_fn(|i| 0x01 + i as u8);
        let eph_secret: [u8; 32] = std::array::from_fn(|i| 0x41 + i as u8);
        let nonce: [u8; 12] = std::array::from_fn(|i| 0xa0 + i as u8);

        assert_eq!(hex::encode(context("drone-0001")), CONTEXT);
        let key = public_key(DRONE_PUBLIC).unwrap();
        let made = seal_to_peer_with(
            eph_secret,
            nonce,
            &key,
            &context("drone-0001"),
            secret.as_bytes(),
        );
        let offer = SealedSecret::from(made.unwrap());
        assert_eq!(serde_json::to_string(&offer).unwrap(), OFFER);

        let drone = KeyPair {
            secret: drone_secret.into(),
            public: key,
        };
        let offer = serde_json::from_str(OFFER).unwrap();
        assert_eq!(open(&drone, "drone-0001", &offer), Ok(secret));
    }
}
