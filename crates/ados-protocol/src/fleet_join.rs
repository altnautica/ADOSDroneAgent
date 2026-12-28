//! The join file: what lets a drone join a ground station's hotspot and fleet
//! with no step on the drone.
//!
//! The ground station mints one file for a batch of drones. It carries the
//! hotspot's name and passphrase and a token that admits up to
//! [`JoinFile::max_uses`] new drones until [`JoinFile::expires_at`]. The file
//! is copied to a drone's boot partition ([`BOOT_FILE`]) or given to the
//! installer; the supervisor takes it from there, keeps it at [`PENDING_FILE`]
//! until the ground station has answered with a slot, and then deletes it.
//!
//! ## Proving who asks
//!
//! A drone that is not registered proves itself with the token. One whose
//! device id is registered has to prove it is that drone, whatever token it
//! carries: with the pairing key it registered ([`JoinRequest::api_key`], or
//! [`JoinRequest::registered_key`] when that key has changed since). One that is
//! known over the radio only never registered a key and shows the relay secret
//! the ground station gave it instead ([`JoinRequest::relay_proof`]), on the
//! ground. Only that drone and its ground station hold either. That is also how a drone whose
//! address changed says so long after the token expired, and why it keeps no
//! token once it has joined.
//!
//! ## Who can listen in
//!
//! Everyone on the hotspot holds its passphrase, so nothing on it is private.
//! The join file therefore carries the ground station's public key
//! ([`JoinFile::gs_key`]), and what the two ends say to each other is sealed
//! with it ([`SealedJoin`], [`SealedAnswer`]): a listener learns nothing, and
//! only the station that made the file can read the join or answer it. The drone
//! first fetches a one-use [`JoinChallenge`], which makes a recorded join
//! worthless.

mod hostname;
mod membership;
mod status;
mod wire;

pub use hostname::{default_hostname, is_image_hostname, rewrite_hosts_body};
pub use membership::{address_toward, membership, FleetMembership, MEMBERSHIP_FILE};
pub use status::{JoinState, JoinStatus, JOIN_STATUS_VERSION};
pub use wire::{
    JoinAnswer, JoinChallenge, JoinRadio, JoinRefusal, JoinReply, JoinRequest, SealedAnswer,
    SealedJoin, E_ADDRESS_IN_USE, E_DEVICE_ID_IN_USE, E_DRONE_IN_FLIGHT, E_DRONE_REGISTERED,
    E_FLEET_FULL, E_JOIN_BUSY, E_JOIN_CHALLENGE, E_JOIN_SEAL, E_JOIN_TOKEN,
};

use std::net::Ipv4Addr;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The format version a join file carries in `v`.
pub const JOIN_FILE_VERSION: u8 = 1;

/// The join file's name wherever an operator handles it.
pub const JOIN_FILE_NAME: &str = "ados-join.json";

/// Where a drone looks for a join file at boot.
pub const BOOT_FILE: &str = "/boot/firmware/ados-join.json";

/// Where a drone keeps the join it has not completed, readable by root alone.
pub const PENDING_FILE: &str = "/etc/ados/fleet-join.json";

/// Where a drone keeps the pairing key it gave a ground station, or is about
/// to: what proves the drone to it when the node's pairing key has changed since.
pub const REGISTERED_KEY_FILE: &str = "/etc/ados/fleet-join.key";

/// The ground station route a drone registers at.
pub const JOIN_ROUTE: &str = "/api/v1/ground-station/fleet/join";

/// The port the ground station answers [`JOIN_ROUTE`] on.
pub const JOIN_PORT: u16 = 8080;

/// Where a ground station keeps the secret half of [`JoinFile::gs_key`],
/// readable by root alone. It is made with the first join file, or once the
/// first drone is registered, and goes with the rest of the folder when the
/// station is reset. From then on the hotspot is the drones' network: see
/// [`crate::pairing_posture::CallerClass::FleetHotspot`].
pub const STATION_KEY_FILE: &str = "/etc/ados/secrets/fleet-station.key";

/// Where a ground station keeps the passphrase of the operator's own Wi-Fi
/// router, readable by root alone. It stays when the router is switched off: the
/// drones and people who know it are still on that network.
pub const FLEET_ROUTER_PSK_FILE: &str = "/etc/ados/fleet-router-passphrase";

/// The most drones one join file admits, and its default.
pub const MAX_USES: u8 = 24;

/// Random bytes in a join token; it travels as twice as many hex digits.
pub const TOKEN_BYTES: usize = 32;

/// The largest join file read, in bytes.
const MAX_FILE_BYTES: u64 = 4096;

/// One join file.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinFile {
    /// [`JOIN_FILE_VERSION`].
    pub v: u8,
    /// The hotspot's network name.
    pub ssid: String,
    /// The hotspot's WPA2 passphrase.
    pub psk: String,
    /// The two-letter country the hotspot runs under, which the drone's Wi-Fi
    /// has to share to see its channels.
    pub country: String,
    /// The ground station's device id.
    pub gs_device_id: String,
    /// The ground station's address on its own hotspot.
    pub gs_addr: Ipv4Addr,
    /// The public key the join is sealed to, as lowercase hex.
    pub gs_key: String,
    /// The token the join request presents, as lowercase hex.
    pub token: String,
    /// When the token stops admitting new drones, in unix seconds.
    pub expires_at: u64,
    /// How many new drones the token admits.
    pub max_uses: u8,
}

/// Never prints the passphrase or the token.
impl std::fmt::Debug for JoinFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinFile")
            .field("ssid", &self.ssid)
            .field("country", &self.country)
            .field("gs_device_id", &self.gs_device_id)
            .field("gs_addr", &self.gs_addr)
            .field("expires_at", &self.expires_at)
            .field("max_uses", &self.max_uses)
            .finish_non_exhaustive()
    }
}

/// Why a join file was refused, in words an operator can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinFileError {
    /// The file could not be read.
    Unreadable(String),
    /// Not JSON, or a field is missing or of the wrong type.
    Malformed(String),
    /// A version this agent does not know.
    Version(u8),
    /// A field that cannot be used, by name.
    Field(&'static str),
}

impl std::fmt::Display for JoinFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(e) => write!(f, "the join file cannot be read: {e}"),
            Self::Malformed(e) => write!(f, "the join file is not valid: {e}"),
            Self::Version(v) => write!(
                f,
                "the join file has version {v}; this agent reads version {JOIN_FILE_VERSION}"
            ),
            Self::Field(name) => write!(f, "the join file's {name} cannot be used"),
        }
    }
}

impl std::error::Error for JoinFileError {}

impl JoinFile {
    /// Read and check a join file's body. An expired file is accepted: only the
    /// ground station's clock decides that, and a drone without one yet would
    /// refuse a good file.
    pub fn parse(body: &[u8]) -> Result<Self, JoinFileError> {
        #[derive(Deserialize)]
        struct Versioned {
            v: u8,
        }
        let malformed = |e: serde_json::Error| JoinFileError::Malformed(e.to_string());
        let Versioned { v } = serde_json::from_slice(body).map_err(malformed)?;
        if v != JOIN_FILE_VERSION {
            return Err(JoinFileError::Version(v));
        }
        let file: Self = serde_json::from_slice(body).map_err(malformed)?;
        file.check()?;
        Ok(file)
    }

    /// Read a join file from disk.
    pub fn read(path: &Path) -> Result<Self, JoinFileError> {
        let unreadable = |e: std::io::Error| JoinFileError::Unreadable(e.to_string());
        let size = std::fs::metadata(path).map_err(unreadable)?.len();
        if size > MAX_FILE_BYTES {
            return Err(JoinFileError::Malformed(format!("{size} bytes")));
        }
        Self::parse(&std::fs::read(path).map_err(unreadable)?)
    }

    /// Write the file at `path`, readable by its owner alone.
    pub fn store(&self, path: &Path) -> std::io::Result<()> {
        let body = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::sidecar::write_atomic(path, &body, 0o600)
    }

    fn check(&self) -> Result<(), JoinFileError> {
        let bad = |ok: bool, name| {
            if ok {
                Ok(())
            } else {
                Err(JoinFileError::Field(name))
            }
        };
        let one_line = |s: &str| !s.chars().any(char::is_control);
        bad(
            (1..=32).contains(&self.ssid.len()) && one_line(&self.ssid),
            "ssid",
        )?;
        bad(
            (8..=63).contains(&self.psk.len()) && one_line(&self.psk),
            "psk",
        )?;
        bad(
            self.country.len() == 2 && self.country.bytes().all(|b| b.is_ascii_uppercase()),
            "country",
        )?;
        bad(
            !self.gs_device_id.is_empty() && one_line(&self.gs_device_id),
            "gs_device_id",
        )?;
        bad(!self.gs_addr.is_unspecified(), "gs_addr")?;
        bad(public_key(&self.gs_key).is_some(), "gs_key")?;
        bad(is_token(&self.token), "token")?;
        bad((1..=MAX_USES).contains(&self.max_uses), "max_uses")
    }
}

/// The 32 bytes of a public key written as [`JoinFile::gs_key`] is.
pub fn public_key(hex_key: &str) -> Option<[u8; 32]> {
    let mut key = [0u8; 32];
    hex::decode_to_slice(hex_key, &mut key).ok()?;
    Some(key)
}

/// Whether `token` has the shape a ground station mints.
pub fn is_token(token: &str) -> bool {
    token.len() == TOKEN_BYTES * 2
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A fresh random token.
pub fn mint_token() -> std::io::Result<String> {
    let mut raw = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut raw).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(hex::encode(raw))
}

/// The digest a token or a pairing key is remembered by, so a file that only
/// has to recognise one never holds it.
pub fn secret_digest(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(secret.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> JoinFile {
        JoinFile {
            v: JOIN_FILE_VERSION,
            ssid: "ADOS-GS-FIELD".into(),
            psk: "correct horse".into(),
            country: "IN".into(),
            gs_device_id: "ground-0001".into(),
            gs_addr: Ipv4Addr::new(192, 168, 4, 1),
            gs_key: "0c".repeat(32),
            token: "ab".repeat(TOKEN_BYTES),
            expires_at: 1_800_000_000,
            max_uses: MAX_USES,
        }
    }

    #[test]
    fn a_stored_file_reads_back_and_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(JOIN_FILE_NAME);
        file().store(&path).unwrap();
        assert_eq!(JoinFile::read(&path), Ok(file()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_file_that_cannot_work_is_refused_by_name() {
        let refused = |edit: fn(&mut JoinFile)| {
            let mut f = file();
            edit(&mut f);
            JoinFile::parse(&serde_json::to_vec(&f).unwrap()).unwrap_err()
        };
        assert_eq!(refused(|f| f.ssid.clear()), JoinFileError::Field("ssid"));
        assert_eq!(refused(|f| f.ssid.push('\n')), JoinFileError::Field("ssid"));
        assert_eq!(
            refused(|f| f.psk = "short".into()),
            JoinFileError::Field("psk")
        );
        assert_eq!(
            refused(|f| f.country = "in".into()),
            JoinFileError::Field("country")
        );
        assert_eq!(
            refused(|f| f.gs_key.truncate(62)),
            JoinFileError::Field("gs_key")
        );
        assert_eq!(
            refused(|f| f.token = "zz".into()),
            JoinFileError::Field("token")
        );
        assert_eq!(
            refused(|f| f.max_uses = 0),
            JoinFileError::Field("max_uses")
        );
        assert_eq!(refused(|f| f.v = 9), JoinFileError::Version(9));
        assert!(matches!(
            JoinFile::parse(b"{\"v\":1}"),
            Err(JoinFileError::Malformed(_))
        ));
    }

    #[test]
    fn the_passphrase_and_the_token_are_never_printed() {
        let f = file();
        let shown = format!("{f:?}");
        assert!(!shown.contains(&f.token) && !shown.contains(&f.psk));
        assert_ne!(mint_token().unwrap(), mint_token().unwrap());
        assert!(is_token(&mint_token().unwrap()));
    }
}
