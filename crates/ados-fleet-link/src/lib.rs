//! The hotspot between a ground station and its drones: every hotspot client
//! holds the same Wi-Fi passphrase, so nothing on it is private and an address
//! says nothing about who answers. The drone's pairing key is the secret the
//! two share. It is never sent: each side proves that it holds it.
//!
//! ## What is on the wire
//!
//! `mac(text)` is HMAC-SHA256 in lowercase hex under
//! `HMAC-SHA256(pairing key, "ados-fleet-link-v1")`. Lines are joined with `\n`.
//!
//! **A request** carries [`TICKET_HEADER`]:
//! `v1|<epoch>|<ms>|<nonce>|<act>|<mac>`, where the mac is over the lines
//! `request`, epoch, ms, nonce, act, METHOD, path with query, length.
//!
//! - `epoch` and `ms` name a moment on the drone's own clock: `epoch` is random
//!   and new each time the drone's service starts, `ms` counts from that start.
//!   No wall clock is read on either side, so one that is wrong, as a drone's
//!   is without internet, changes nothing, and one that jumps back at a restart
//!   makes no old ticket good again.
//! - `nonce` is 32 hex digits, taken once.
//! - `act` is `do`, or `show` for a request that is admitted by something else
//!   and only wants the answer proven.
//! - `length` is the value of [`LENGTH_HEADER`], empty without one.
//!
//! **A ticket for another moment** (the first one always is: its epoch is `-`)
//! is refused with a 401 and [`CHALLENGE_HEADER`]: `<epoch>|<ms>|<mac>`, over
//! `challenge`, epoch, ms. A caller whose mac is wrong gets no challenge.
//!
//! **The answer** to an admitted request carries [`PROOF_HEADER`]:
//! `<ms>|<names>|<mac>`, over `answer`, the request's nonce, the status, ms, and
//! one line `name:value` per header, in the order of `names`, which is a
//! comma-separated list. A header the list leaves out is not the drone's word.
//!
//! **A WebSocket** is signed from its 101 on. The 101 is proven like any answer
//! and carries [`NONCE_HEADER`], 32 hex digits the drone takes once. Both sides
//! then send records of at most [`seal::MAX_PIECE`] bytes instead of the bare
//! stream: `<u32 big-endian size><bytes><first 16 bytes of the mac>`. The mac is
//! over the record's number, from 0 as a big-endian u64, a newline and the bytes.
//! Its key is the raw mac over the lines `socket`, `up` (from the station) or
//! `down`, the ticket's nonce, the drone's nonce, and the path with query.
//!
//! A record is one write of the WebSocket: a message, or the messages that went
//! out together. So nothing can be put in, changed, repeated, reordered, left
//! out in the middle or brought over from another socket, not even by whoever
//! passed the handshake on: the first wrong record ends the connection, and the
//! usual redial follows. A socket opened with a ticket never takes a byte that is
//! not in a record. Ping and close frames are inside the records as well. Cutting
//! the stream stays possible, as it is for anybody who can cut the Wi-Fi.
//!
//! A client that is not the station shows no ticket, and its sockets are as they
//! always were.
//!
//! **A body**, in either direction, is cut into pieces of at most
//! [`seal::MAX_PIECE`] bytes: `<u32 big-endian size><bytes><32-byte mac>`, over
//! the lines `up` or `down`, the request's nonce, the piece's number from 0, and
//! the bytes. An empty piece ends it. Each piece is checked before it is handed
//! on, so an endless stream is as good as a short answer, and a cut one is seen.
//! [`LENGTH_HEADER`] carries the length the body had, or `?`; without it a
//! request has no body. An answer to HEAD and a 1xx, 204 or 304 has none either.
//!
//! ## What it does not do
//!
//! It hides nothing: whoever has the passphrase can read the traffic.

mod gate;
mod key;
pub mod seal;
mod socket;
mod station;

pub use gate::{refuse, Admission, Arrival, Gate};
pub use socket::{Line, LinkStream};
pub use station::{Answer, Dial, LinkError, Peer, Sent, Socket, Station};

/// The header a request is admitted by.
pub const TICKET_HEADER: &str = "x-ados-link-ticket";
/// The header of a refusal that says which moment a ticket has to name.
pub const CHALLENGE_HEADER: &str = "x-ados-link-challenge";
/// The header that proves an answer.
pub const PROOF_HEADER: &str = "x-ados-link-proof";
/// The header with the length a sealed body had before it was sealed.
pub const LENGTH_HEADER: &str = "x-ados-link-length";
/// The header of a 101 with the drone's half of what the socket's keys are made
/// from.
pub const NONCE_HEADER: &str = "x-ados-link-nonce";

/// Header names neither side vouches for: each hop writes its own.
const HOP_HEADERS: [&str; 5] = [
    "connection",
    "upgrade",
    "transfer-encoding",
    "keep-alive",
    "date",
];

/// What a ticket asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The rights of the pairing key.
    Do,
    /// Only a proven answer; what admits the request is something else.
    Show,
}

impl Act {
    fn word(self) -> &'static str {
        match self {
            Self::Do => "do",
            Self::Show => "show",
        }
    }
}

/// Whether an answer with `status` to `method` has no body.
fn bodyless(method: &http::Method, status: http::StatusCode) -> bool {
    method == http::Method::HEAD
        || status.is_informational()
        || status == http::StatusCode::NO_CONTENT
        || status == http::StatusCode::NOT_MODIFIED
}

#[cfg(test)]
mod tests;
