//! The MAVLink 2 signing keys a node holds, and the signature itself.
//!
//! The control plane stages a key here before it sends it to the flight
//! controller, and the router signs with what this file holds. The flight
//! controller never acknowledges a new key, so the file keeps two: the
//! `current` key, which it was last seen signing with, and a `pending` one it
//! may have taken. Whichever is cut short between sending and storing, the
//! working key is one of the two, and a signed frame from the flight
//! controller says which.
//!
//! The file is the 32 bytes of the current key, followed by the 32 bytes of
//! the pending one when there is one. An all-zero current key stands for
//! "none" (MAVLink reads an all-zero key as signing off, so it is never one).

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::mavlink::{frame_total_len, is_signed};

/// Length of a signing key.
pub const KEY_LEN: usize = 32;
/// Length of the truncated hash that ends a signed frame.
pub const HASH_LEN: usize = 6;
/// The key file's name, in the agent config directory.
pub const KEY_FILE: &str = "mavlink-signing.key";

/// A 32-byte signing key.
pub type Key = [u8; KEY_LEN];

/// The first six bytes of `sha256(key ‖ signed)`, where `signed` is the frame
/// from its start byte through the link id and timestamp.
#[must_use]
pub fn signature(key: &Key, signed: &[u8]) -> [u8; HASH_LEN] {
    let digest = Sha256::new()
        .chain_update(key)
        .chain_update(signed)
        .finalize();
    let mut out = [0; HASH_LEN];
    out.copy_from_slice(&digest[..HASH_LEN]);
    out
}

/// Whether `frame` is one whole MAVLink 2 frame signed with `key`.
#[must_use]
pub fn signed_with(frame: &[u8], key: &Key) -> bool {
    if !is_signed(frame) || frame_total_len(frame) != Some(frame.len()) {
        return false;
    }
    let (signed, hash) = frame.split_at(frame.len() - HASH_LEN);
    signature(key, signed) == *hash
}

/// The keys the node holds. Zeroed on drop, and never printed.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct NodeKeys {
    /// The key the flight controller was last seen signing with.
    pub current: Option<Key>,
    /// A key sent to the flight controller and not seen in use yet.
    pub pending: Option<Key>,
}

impl std::fmt::Debug for NodeKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeKeys")
            .field("current", &self.current.is_some())
            .field("pending", &self.pending.is_some())
            .finish()
    }
}

impl Drop for NodeKeys {
    fn drop(&mut self) {
        for key in [&mut self.current, &mut self.pending] {
            if let Some(k) = key.as_mut() {
                k.fill(0);
            }
        }
    }
}

impl NodeKeys {
    /// The keys stored at `path`; none when the file is absent or malformed.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(mut bytes) = std::fs::read(path) else {
            return Self::default();
        };
        let key = |at: usize| {
            let k = Key::try_from(bytes.get(at..at + KEY_LEN)?).ok()?;
            (k != [0; KEY_LEN]).then_some(k)
        };
        let keys = match bytes.len() {
            KEY_LEN => Self {
                current: key(0),
                pending: None,
            },
            n if n == 2 * KEY_LEN => Self {
                current: key(0),
                pending: key(KEY_LEN),
            },
            _ => Self::default(),
        };
        bytes.fill(0);
        keys
    }

    /// Store the keys at `path` (0600) in one atomic replacement, or remove
    /// the file when there are none.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if self.current.is_none() && self.pending.is_none() {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let mut bytes = [0u8; 2 * KEY_LEN];
        bytes[..KEY_LEN].copy_from_slice(&self.current.unwrap_or_default());
        bytes[KEY_LEN..].copy_from_slice(&self.pending.unwrap_or_default());
        let len = if self.pending.is_some() {
            2 * KEY_LEN
        } else {
            KEY_LEN
        };
        let stored = crate::sidecar::write_atomic(path, &bytes[..len], 0o600);
        bytes.fill(0);
        stored
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Key = [1; KEY_LEN];
    const B: Key = [2; KEY_LEN];

    fn keys(current: Option<Key>, pending: Option<Key>) -> NodeKeys {
        NodeKeys { current, pending }
    }

    #[test]
    fn every_key_state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        for state in [
            keys(Some(A), None),
            keys(Some(A), Some(B)),
            keys(None, Some(B)),
        ] {
            state.save(&path).unwrap();
            assert_eq!(NodeKeys::load(&path), state);
        }
        keys(None, None).save(&path).unwrap();
        assert!(!path.exists());
        keys(None, None).save(&path).unwrap();
        assert_eq!(NodeKeys::load(&path), keys(None, None));
    }

    #[test]
    fn a_file_of_the_wrong_length_holds_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KEY_FILE);
        for len in [0, 31, 33, 63, 65] {
            std::fs::write(&path, vec![7u8; len]).unwrap();
            assert_eq!(NodeKeys::load(&path), keys(None, None), "{len} bytes");
        }
    }

    #[test]
    fn debug_output_carries_no_key_byte() {
        let shown = format!("{:?}", keys(Some([0xAB; KEY_LEN]), Some([0xCD; KEY_LEN])));
        assert_eq!(shown, "NodeKeys { current: true, pending: true }");
    }

    #[test]
    fn a_signature_holds_for_its_key_and_its_bytes_only() {
        // A signed v2 frame with a two-byte payload, link id 0, timestamp 1.
        let mut frame = vec![0xFD, 2, 1, 0, 0, 1, 1, 0, 0, 0, 9, 9, 0, 0];
        frame.extend([0, 1, 0, 0, 0, 0, 0]);
        let hash = signature(&A, &frame);
        frame.extend(hash);
        assert!(signed_with(&frame, &A));
        assert!(!signed_with(&frame, &B));
        assert!(!signed_with(&frame[..frame.len() - 1], &A));
        let mut altered = frame.clone();
        altered[10] = 8;
        assert!(!signed_with(&altered, &A));
        let mut unsigned = frame;
        unsigned[2] = 0;
        assert!(!signed_with(&unsigned, &A));
    }
}
