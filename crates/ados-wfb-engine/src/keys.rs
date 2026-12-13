//! Link key files.
//!
//! A key file is 64 bytes: the holder's X25519 secret key followed by the
//! peer's public key. A link uses two files made together: `drone.key` (drone
//! secret, ground public) and `gs.key` (ground secret, drone public).
//! Keypairs come from a random seed or from a password (Argon2i v1.3, 4
//! passes, 32 MiB, salt `"wifibroadcastkey"`, 64-byte output split into the
//! drone and ground seeds); a seed becomes a keypair by taking the first 32
//! bytes of its SHA-512 digest as the secret key.

use std::fmt;
use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use crypto_box::SecretKey;
use sha2::{Digest, Sha512};

/// Length of a key file.
pub const KEY_FILE_LEN: usize = 64;

const KEYGEN_SALT: &[u8; 16] = b"wifibroadcastkey";
const ARGON2I_PASSES: u32 = 4;
const ARGON2I_MEMORY_KIB: u32 = 32 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("key file I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("key file must be exactly {KEY_FILE_LEN} bytes, found {0}")]
    BadLength(usize),
    #[error("operating system random source failed: {0}")]
    Random(getrandom::Error),
    #[error("password key derivation failed: {0}")]
    Derive(argon2::Error),
}

/// One side's key file: own secret key and the peer's public key.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPair {
    pub secret: [u8; 32],
    pub peer_public: [u8; 32],
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyPair")
            .field("secret", &"<redacted>")
            .field("peer_public", &HexBytes(&self.peer_public))
            .finish()
    }
}

struct HexBytes<'a>(&'a [u8]);

impl fmt::Debug for HexBytes<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl KeyPair {
    /// Parses the 64-byte key file layout.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KeyError> {
        if bytes.len() != KEY_FILE_LEN {
            return Err(KeyError::BadLength(bytes.len()));
        }
        let mut secret = [0u8; 32];
        let mut peer_public = [0u8; 32];
        secret.copy_from_slice(&bytes[..32]);
        peer_public.copy_from_slice(&bytes[32..]);
        Ok(Self {
            secret,
            peer_public,
        })
    }

    /// The 64-byte key file contents.
    pub fn to_bytes(&self) -> [u8; KEY_FILE_LEN] {
        let mut out = [0u8; KEY_FILE_LEN];
        out[..32].copy_from_slice(&self.secret);
        out[32..].copy_from_slice(&self.peer_public);
        out
    }

    /// Public key matching this file's secret key.
    pub fn public(&self) -> [u8; 32] {
        public_from_secret(&self.secret)
    }
}

/// Reads a key file; anything but exactly 64 bytes is `KeyError::BadLength`.
pub fn load_keypair(path: &Path) -> Result<KeyPair, KeyError> {
    KeyPair::from_bytes(&std::fs::read(path)?)
}

/// The matched pair of key files for one link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkKeys {
    /// Drone side: drone secret, ground public.
    pub drone: KeyPair,
    /// Ground side: ground secret, drone public.
    pub gs: KeyPair,
}

impl LinkKeys {
    pub(crate) fn from_seeds(drone_seed: &[u8], gs_seed: &[u8]) -> Self {
        let (drone_public, drone_secret) = seed_keypair(drone_seed);
        let (gs_public, gs_secret) = seed_keypair(gs_seed);
        Self {
            drone: KeyPair {
                secret: drone_secret,
                peer_public: gs_public,
            },
            gs: KeyPair {
                secret: gs_secret,
                peer_public: drone_public,
            },
        }
    }
}

/// Fresh random link keys.
pub fn generate_keys() -> Result<LinkKeys, KeyError> {
    let mut seeds = [0u8; 64];
    getrandom::fill(&mut seeds).map_err(KeyError::Random)?;
    Ok(LinkKeys::from_seeds(&seeds[..32], &seeds[32..]))
}

/// Link keys computed from a password; the same password always yields the
/// same pair.
pub fn derive_keys(password: &str) -> Result<LinkKeys, KeyError> {
    let params =
        Params::new(ARGON2I_MEMORY_KIB, ARGON2I_PASSES, 1, Some(64)).map_err(KeyError::Derive)?;
    let mut seeds = [0u8; 64];
    Argon2::new(Algorithm::Argon2i, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), KEYGEN_SALT, &mut seeds)
        .map_err(KeyError::Derive)?;
    Ok(LinkKeys::from_seeds(&seeds[..32], &seeds[32..]))
}

/// `(public, secret)` for a 32-byte seed.
pub fn seed_keypair(seed: &[u8]) -> ([u8; 32], [u8; 32]) {
    let digest = Sha512::digest(seed);
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&digest[..32]);
    (public_from_secret(&secret), secret)
}

fn public_from_secret(secret: &[u8; 32]) -> [u8; 32] {
    *SecretKey::from(*secret).public_key().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_files_that_are_not_64_bytes() {
        for len in [0usize, 63, 65, 128] {
            match KeyPair::from_bytes(&vec![0u8; len]) {
                Err(KeyError::BadLength(n)) => assert_eq!(n, len),
                other => panic!("len {len}: {other:?}"),
            }
        }
    }

    #[test]
    fn generated_files_cross_reference_each_other() {
        let keys = generate_keys().unwrap();
        assert_eq!(keys.drone.peer_public, keys.gs.public());
        assert_eq!(keys.gs.peer_public, keys.drone.public());
        let round = KeyPair::from_bytes(&keys.drone.to_bytes()).unwrap();
        assert_eq!(round, keys.drone);
    }

    #[test]
    fn debug_output_hides_the_secret() {
        let kp = KeyPair {
            secret: [0xab; 32],
            peer_public: [0x01; 32],
        };
        let text = format!("{kp:?}");
        assert!(!text.contains("abab"));
        assert!(text.contains("0101"));
    }
}
