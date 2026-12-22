//! A Meshtastic node on its serial client API.
//!
//! The node owns its radio: it sits on one preset slot of its region, runs its
//! own channel-activity detection and rebroadcasts other nodes' packets. The
//! bridge sets the node's region and transmit power to the plan
//! ([`Meshtastic::apply_plan`]), forwards the lane's beacons as position
//! packets and text frames as text messages, and hands positions heard from
//! other nodes up as [`RxEvent::MeshPosition`]. The node's own
//! `DeviceMetrics.air_util_tx` is reported so the governor can account
//! rebroadcasts it did not originate.

mod codec;
mod msg;
mod pb;
mod session;
#[cfg(test)]
mod tests;

pub use codec::region_code;
pub use session::Meshtastic;
