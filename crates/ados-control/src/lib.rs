//! The agent's HTTP front (`ados-control`): the one server every client talks
//! to, on the trusted local Unix socket and the LAN TCP port `:8080`.
//!
//! It serves the agent's `/api/*` surface natively: status, pairing, commands,
//! configuration, the ground-station, video, radio, plugin and pilot routes, all
//! registered once in the native route table ([`routes`], [`routing`]). Five
//! prefixes stay with the residual Python app ([`routing::PERMANENT_PYTHON_PREFIXES`]:
//! vision, setup, both peripherals prefixes and display), which the front
//! authenticates and then forwards over the app's internal socket ([`proxy`]).
//! It also relays `/hls/*` to mediamtx and serves the operator UI bundles.
//!
//! This crate carries the dual-listener serve loop and its auth edge
//! ([`serve`], [`auth`], [`proxy_auth`]), the shared app state ([`state`]), the
//! routes, and the daemon lifecycle ([`run_with_paths`]) that runs under the
//! `ados-control` systemd unit.

pub mod ar;
pub mod armed_guard;
pub mod auth;
pub mod battery;
pub mod config;
pub mod config_store;
pub mod daemon;
pub mod dashboard_pin;
pub mod fc_target;
pub mod hw_local;
pub mod ipc;
pub mod mcp;
pub mod mdns;
pub mod pairing_store;
pub mod param_store;
pub mod probe;
pub mod profile;
pub mod proxy;
pub mod proxy_auth;
pub mod routes;
pub mod routing;
pub mod runtime_mode;
pub mod security_state;
pub mod serve;
pub(crate) mod sidecar;
pub mod state;
pub mod vehicle_guard;
mod wfb_pair_state;

pub use daemon::{run_daemon, run_with_paths, DaemonPaths, WATCHDOG_PING_INTERVAL};

/// Canonical runtime paths. The control socket lives under `/run/ados` (tmpfs);
/// the pairing-state file lives under `/etc/ados` (persistent). The TCP port is
/// the LAN front the GCS reaches the agent on.
pub mod paths {
    use std::path::PathBuf;

    /// Control socket: the trusted local plane (the on-box CLI), under the run
    /// directory.
    pub fn control_socket() -> PathBuf {
        ados_protocol::paths::run_path("control.sock")
    }
    /// The LAN TCP port the native front owns. `ADOS_CONTROL_PORT` overrides it.
    pub const FRONT_TCP_PORT: u16 = 8080;
}
