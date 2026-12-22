//! The core of the agent's HTTP front (`ados-control`): what every route domain
//! shares.
//!
//! It carries the dual-listener serve loop and its LAN-edge auth ([`serve`],
//! [`auth`], [`proxy_auth`]), the native route table and its matcher
//! ([`routes::table`], [`routing`]), the forward to the residual Python app
//! ([`proxy`]), the shared app state ([`state`]) with its IPC clients ([`ipc`])
//! and the navigation hub ([`nav`]), and the route seams the domain crates build
//! on ([`routes`]: error bodies, the profile gate, the WebSocket handshake and
//! the ticket mint). The Wi-Fi client writes ([`network_write`]) and the unit
//! restart ([`service_control`]) live here because more than one domain uses
//! them.
//!
//! The route domains live in their own crates (ground station, plugins, flight);
//! the `ados-control` binary composes them into one router over this state.

pub mod auth;
pub mod battery;
pub mod config;
pub mod config_store;
pub mod dashboard_pin;
pub mod fc_target;
pub mod hw_local;
pub mod ipc;
pub mod mcp;
pub mod nav;
pub mod network_write;
pub mod pairing_store;
pub mod param_store;
pub mod plugin_sidecar;
pub mod probe;
pub mod profile;
pub mod proxy;
pub mod proxy_auth;
pub mod readings;
pub mod routes;
pub mod routing;
pub mod runtime_mode;
pub mod security_state;
pub mod serve;
pub mod service_control;
pub mod sidecar;
pub mod state;
pub mod ttl_cache;
pub mod vehicle_guard;
pub mod wfb_pair_state;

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
