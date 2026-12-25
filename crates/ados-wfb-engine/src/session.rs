//! Session packets.
//!
//! Wire layout: `0x02 | nonce:[u8; 24] | crypto_box(session data)`, the box
//! sealed with the transmitter's secret key and the receiver's public key.
//! Session data is `epoch:u64 | channel_id:u32 | fec_type:u8 | k:u8 | n:u8 |
//! session_key:[u8; 32]`, big-endian, optionally followed by TLV attributes
//! that receivers skip. A transmitter re-announces its packet every second
//! while active; receivers adopt a new session when its key changes and its
//! epoch is not below the one they hold.

use crate::crypto::{AuthError, KeyRng, SessionBox, BOX_MAC_LEN, BOX_NONCE_LEN, SESSION_KEY_LEN};
use crate::wire::{FEC_VDM_RS, MAX_SESSION_PACKET_SIZE, PACKET_SESSION};

/// Fixed part of the session data.
pub const SESSION_DATA_LEN: usize = 8 + 4 + 3 + SESSION_KEY_LEN;
/// Session packet without TLV attributes.
pub const SESSION_PACKET_LEN: usize = 1 + BOX_NONCE_LEN + SESSION_DATA_LEN + BOX_MAC_LEN;

/// Decoded session data.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionData {
    /// Receivers drop sessions whose epoch is below the one they hold.
    pub epoch: u64,
    pub channel_id: u32,
    pub fec_type: u8,
    pub fec_k: u8,
    pub fec_n: u8,
    pub session_key: [u8; SESSION_KEY_LEN],
}

impl std::fmt::Debug for SessionData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionData")
            .field("epoch", &self.epoch)
            .field("channel_id", &format_args!("{:#010x}", self.channel_id))
            .field("fec_type", &self.fec_type)
            .field("fec_k", &self.fec_k)
            .field("fec_n", &self.fec_n)
            .field("session_key", &"<redacted>")
            .finish()
    }
}

impl SessionData {
    pub fn encode(&self) -> [u8; SESSION_DATA_LEN] {
        let mut out = [0u8; SESSION_DATA_LEN];
        out[..8].copy_from_slice(&self.epoch.to_be_bytes());
        out[8..12].copy_from_slice(&self.channel_id.to_be_bytes());
        out[12] = self.fec_type;
        out[13] = self.fec_k;
        out[14] = self.fec_n;
        out[15..].copy_from_slice(&self.session_key);
        out
    }

    /// Parses the fixed fields; trailing TLV attributes are ignored.
    pub fn decode(plain: &[u8]) -> Option<Self> {
        let fixed = plain.get(..SESSION_DATA_LEN)?;
        let mut session_key = [0u8; SESSION_KEY_LEN];
        session_key.copy_from_slice(&fixed[15..]);
        Some(Self {
            epoch: u64::from_be_bytes(fixed[..8].try_into().ok()?),
            channel_id: u32::from_be_bytes(fixed[8..12].try_into().ok()?),
            fec_type: fixed[12],
            fec_k: fixed[13],
            fec_n: fixed[14],
            session_key,
        })
    }
}

/// Why a session packet was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("session packet has invalid length {0}")]
    BadLength(usize),
    #[error("session packet failed authentication")]
    Auth,
}

impl From<AuthError> for SessionError {
    fn from(_: AuthError) -> Self {
        SessionError::Auth
    }
}

/// Builds a session packet.
pub(crate) fn seal(data: &SessionData, nonce: &[u8; BOX_NONCE_LEN], sbox: &SessionBox) -> Vec<u8> {
    let mut packet = Vec::with_capacity(SESSION_PACKET_LEN);
    packet.push(PACKET_SESSION);
    packet.extend_from_slice(nonce);
    sbox.seal(nonce, &data.encode(), &mut packet);
    packet
}

/// Opens a session packet (type byte included); `scratch` receives the
/// plaintext. Field validation is the caller's.
pub(crate) fn open(
    packet: &[u8],
    sbox: &SessionBox,
    scratch: &mut Vec<u8>,
) -> Result<SessionData, SessionError> {
    if packet.len() < SESSION_PACKET_LEN || packet.len() > MAX_SESSION_PACKET_SIZE {
        return Err(SessionError::BadLength(packet.len()));
    }
    let mut nonce = [0u8; BOX_NONCE_LEN];
    nonce.copy_from_slice(&packet[1..1 + BOX_NONCE_LEN]);
    sbox.open(&nonce, &packet[1 + BOX_NONCE_LEN..], scratch)?;
    SessionData::decode(scratch).ok_or(SessionError::BadLength(packet.len()))
}

/// A transmitter's current session: its data key and the sealed packet that
/// announces it.
pub(crate) struct TxSession {
    pub(crate) key: [u8; SESSION_KEY_LEN],
    pub(crate) packet: Vec<u8>,
}

impl TxSession {
    /// Starts a session with a fresh key and nonce drawn from `rng`.
    pub(crate) fn start(
        rng: &mut KeyRng,
        sbox: &SessionBox,
        epoch: u64,
        channel_id: u32,
        fec_k: u8,
        fec_n: u8,
    ) -> Self {
        let mut session_key = [0u8; SESSION_KEY_LEN];
        let mut nonce = [0u8; BOX_NONCE_LEN];
        rng.fill(&mut session_key);
        rng.fill(&mut nonce);
        let data = SessionData {
            epoch,
            channel_id,
            fec_type: FEC_VDM_RS,
            fec_k,
            fec_n,
            session_key,
        };
        Self {
            key: session_key,
            packet: seal(&data, &nonce, sbox),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_round_trips_and_ignores_tags() {
        let data = SessionData {
            epoch: 0x0102_0304_0506_0708,
            channel_id: 0x0a0b_0c01,
            fec_type: FEC_VDM_RS,
            fec_k: 8,
            fec_n: 12,
            session_key: [0x5a; 32],
        };
        let mut bytes = data.encode().to_vec();
        assert_eq!(&bytes[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        bytes.extend_from_slice(&[1, 2, 0, 0xaa, 0xbb]);
        assert_eq!(SessionData::decode(&bytes), Some(data));
        assert_eq!(SessionData::decode(&bytes[..SESSION_DATA_LEN - 1]), None);
    }

    #[test]
    fn debug_hides_the_session_key() {
        let data = SessionData {
            epoch: 0,
            channel_id: 1,
            fec_type: 1,
            fec_k: 1,
            fec_n: 2,
            session_key: [0xcd; 32],
        };
        assert!(!format!("{data:?}").contains("cdcd"));
    }
}
