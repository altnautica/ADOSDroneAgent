//! The credential that reads a node's live video over RTSP from the LAN.
//!
//! The media server's RTSP listener (`:8554`) faces the network so an offload
//! node can pull the feed. A reader on this machine needs no credential; any
//! other reader signs in as [`RTSP_READ_USER`] with a password derived from the
//! node's pairing key, so everything that holds the pairing key can compute it
//! and it cannot be turned back into that key. A node that is not paired has no
//! password, and its RTSP feed is served to this machine alone.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::mcp_token::hkdf_sha256_32;
use crate::pairing_posture::{load_pairing, Pairing};

/// The media-server user a LAN reader signs in as.
pub const RTSP_READ_USER: &str = "viewer";

/// The HKDF salt that keeps this key apart from every other key derived from
/// the pairing key.
const RTSP_READ_HKDF_SALT: &[u8] = b"ados/rtsp-read/v1";

/// Characters in a key.
const KEY_CHARS: usize = 64;

/// The RTSP read password of a paired node: 64 lowercase hex characters, so it
/// goes into a URL as it is. One that arrives over the wire is refused when it
/// is anything else.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RtspReadKey(String);

impl RtspReadKey {
    /// The password of the node paired with `api_key`.
    pub fn derive(api_key: &str) -> Self {
        Self(hex::encode(hkdf_sha256_32(
            RTSP_READ_HKDF_SALT,
            api_key.as_bytes(),
            b"",
        )))
    }

    /// The password of the node whose pairing file is at `pairing_json`. `None`
    /// when it is not paired, or its pairing cannot be read.
    pub fn load(pairing_json: &Path) -> Option<Self> {
        match load_pairing(pairing_json) {
            Pairing::Paired(api_key) => Some(Self::derive(&api_key)),
            Pairing::Unpaired | Pairing::Unreadable => None,
        }
    }

    /// The password itself.
    pub fn secret(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RtspReadKey {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if text.len() == KEY_CHARS && text.bytes().all(hex) {
            Ok(Self(text))
        } else {
            Err("not an RTSP read key")
        }
    }
}

impl From<RtspReadKey> for String {
    fn from(key: RtspReadKey) -> Self {
        key.0
    }
}

/// Never prints the password.
impl std::fmt::Debug for RtspReadKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RtspReadKey(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_the_documented_hkdf_and_never_printed() {
        let key = RtspReadKey::derive("pairing-key");
        // HKDF-SHA256(ikm = "pairing-key", salt = "ados/rtsp-read/v1", info = "").
        assert_eq!(
            key.secret(),
            "36e7605ecc6e59e9b84475aee9dafebe07f09a46190a47990336cf6da0b61f15"
        );
        assert_ne!(key, RtspReadKey::derive("another-key"));
        assert!(!format!("{key:?}").contains(key.secret()));
    }

    #[test]
    fn only_a_paired_node_has_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pairing.json");
        assert_eq!(RtspReadKey::load(&path), None, "no pairing file");
        for unpaired in ["{}", r#"{"paired":false,"api_key":"k"}"#, "{broken"] {
            std::fs::write(&path, unpaired).unwrap();
            assert_eq!(RtspReadKey::load(&path), None, "{unpaired}");
        }
        std::fs::write(&path, r#"{"paired":true,"api_key":"k"}"#).unwrap();
        assert_eq!(RtspReadKey::load(&path), Some(RtspReadKey::derive("k")));
    }

    #[test]
    fn a_key_off_the_wire_is_hex_or_refused() {
        let key = RtspReadKey::derive("k");
        let wire = serde_json::to_value(&key).unwrap();
        assert_eq!(wire, key.secret());
        assert_eq!(serde_json::from_value::<RtspReadKey>(wire).unwrap(), key);

        let upper = key.secret().to_uppercase();
        let injected = format!("{}'\nfile '/etc/passwd", &key.secret()[..40]);
        for bad in ["", "abc", upper.as_str(), injected.as_str()] {
            assert!(serde_json::from_value::<RtspReadKey>(bad.into()).is_err());
        }
    }
}
