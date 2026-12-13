//! Link engine speaking the wfb-ng wire format over raw 802.11 frames.
//!
//! A plane is one `(link_id, radio_port)` stream. [`WfbTx`] turns payloads
//! into sealed, FEC-protected MPDUs; [`WfbRx`] turns received MPDUs (or
//! relay-forwarded wfb packets) back into payloads. [`Tunnel`] carries IP
//! packets over a transmit/receive plane pair. The engine moves bytes only:
//! sockets, radios and timers belong to the caller.
//!
//! Wire format summary (see [`wire`]):
//! * 802.11 header with `'W' 'B' | channel_id` in addresses 2 and 3, where
//!   `channel_id = link_id << 8 | radio_port` ([`frame`]);
//! * session packets carrying the FEC parameters and the per-session data key,
//!   sealed with `crypto_box` between the two key files of a link
//!   ([`session`], [`KeyPair`]);
//! * data fragments sealed with ChaCha20-Poly1305 under the session key, in
//!   blocks of `k` data plus `n - k` Reed-Solomon parity fragments ([`fec`]).

mod crypto;
pub mod fec;
pub mod forward;
pub mod frame;
mod gf;
mod keys;
pub mod radiotap;
mod ring;
mod rx;
pub mod session;
mod stats;
mod tunnel;
mod tx;
pub mod wire;

pub use frame::{channel_id, hash_link_domain, FrameType};
pub use keys::{
    derive_keys, generate_keys, load_keypair, seed_keypair, KeyError, KeyPair, LinkKeys,
    KEY_FILE_LEN,
};
pub use rx::{RxConfig, RxMeta, WfbRx};
pub use stats::{AntennaStats, RxStats, SessionInfo, TxStats};
pub use tunnel::{Tunnel, TunnelStats, AGG_TIMEOUT, KEEPALIVE_INTERVAL, TUNNEL_MTU, TUN_MTU};
pub use tx::{OutFrame, RateSel, TxConfig, TxError, WfbTx};

#[cfg(test)]
mod fixture_tests;
