//! MAVLink frame boundaries and header fields (always built), the generated
//! wire table (CRC_EXTRA and payload lengths, always built), and with the
//! `mavlink` feature the codec for the ardupilotmega dialect.
//!
//! The framing half reads headers only, so a service that merely forwards or
//! routes frames (the ground station, the aux lane) does not compile the
//! dialect. The codec half wraps `rust-mavlink`.

mod frames;
pub use frames::*;

pub mod wire;

#[cfg(feature = "mavlink")]
mod dialect;
#[cfg(feature = "mavlink")]
pub use dialect::*;
