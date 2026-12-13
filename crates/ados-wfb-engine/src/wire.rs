//! Packet layout constants of the wfb-ng wire format. Multi-byte header
//! fields are big-endian.
//!
//! A frame is `802.11 header | wfb packet`. The wfb packet is either
//! * data: `0x01 | nonce:u64 | sealed(flags:u8 | size:u16 | payload) | tag`,
//!   where `nonce = (block_idx << 8) | fragment_idx`, or
//! * session: `0x02 | nonce:[u8; 24] | box(session data)`.

use std::time::Duration;

/// Largest injected frame including every wfb header.
pub const WIFI_MTU: usize = 4045;
/// 802.11 header carried by every frame.
pub const IEEE80211_HEADER_LEN: usize = 24;
/// Data packet header: type byte plus the 64-bit nonce.
pub const BLOCK_HEADER_LEN: usize = 9;
/// Plaintext fragment header: flags plus the payload size.
pub const PACKET_HEADER_LEN: usize = 3;
/// Poly1305 tag appended to every sealed data fragment.
pub const AEAD_TAG_LEN: usize = 16;

/// Largest application payload one data fragment carries.
pub const MAX_PAYLOAD_SIZE: usize =
    WIFI_MTU - IEEE80211_HEADER_LEN - BLOCK_HEADER_LEN - AEAD_TAG_LEN - PACKET_HEADER_LEN;
/// Largest plaintext fragment (header plus payload, or a parity fragment).
pub const MAX_FEC_PAYLOAD: usize =
    WIFI_MTU - IEEE80211_HEADER_LEN - BLOCK_HEADER_LEN - AEAD_TAG_LEN;
/// Largest wfb packet after the 802.11 header.
pub const MAX_FORWARDER_PACKET_SIZE: usize = WIFI_MTU - IEEE80211_HEADER_LEN;
/// Largest session packet after the 802.11 header.
pub const MAX_SESSION_PACKET_SIZE: usize = WIFI_MTU - IEEE80211_HEADER_LEN;

pub const PACKET_DATA: u8 = 0x01;
pub const PACKET_SESSION: u8 = 0x02;

/// The only FEC type on the wire: Reed-Solomon on a Vandermonde matrix.
pub const FEC_VDM_RS: u8 = 0x01;

/// Fragment flag: padding fragment that closes a block, never delivered.
pub const FLAG_FEC_ONLY: u8 = 0x01;

/// Bits of the block index carried in the nonce.
pub const BLOCK_IDX_MASK: u64 = (1 << 56) - 1;
/// A transmitter starts a fresh session key before passing this block index.
pub const MAX_BLOCK_IDX: u64 = (1 << 55) - 1;

/// Period of session-key re-announcement while a transmitter is active.
pub const SESSION_ANNOUNCE_INTERVAL: Duration = Duration::from_millis(1000);
