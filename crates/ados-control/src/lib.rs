//! The agent's HTTP front (`ados-control`): the one server every client talks
//! to, on the trusted local Unix socket and the LAN TCP port `:8080`.
//!
//! It serves the agent's `/api/*` surface natively: status, pairing, commands,
//! configuration, the ground-station, video, vision, radio, plugin and pilot
//! routes, all registered once in the native route table ([`routes`]). Four
//! prefixes stay with the residual Python app
//! ([`ados_control_core::routing::PERMANENT_PYTHON_PREFIXES`]: setup, both
//! peripherals prefixes and display), which the front authenticates and then
//! forwards over the app's internal socket. It also relays `/hls/*` to
//! mediamtx and serves the operator UI bundles.
//!
//! The serve loop, the LAN-edge auth, the shared app state and the route seams
//! live in `ados-control-core`; the route domains in their own crates. This
//! crate composes them into the served router over [`front::FrontState`],
//! carries the remaining routes, the armed interlock ([`armed_guard`]) and the
//! daemon lifecycle ([`run_with_paths`]) that runs under the `ados-control`
//! systemd unit.

pub mod armed_guard;
pub mod armed_judgement;
#[cfg(unix)]
pub mod daemon;
pub mod front;
pub mod mdns;
pub mod routes;

#[cfg(unix)]
pub use daemon::{run_daemon, run_with_paths, DaemonPaths, WATCHDOG_PING_INTERVAL};
