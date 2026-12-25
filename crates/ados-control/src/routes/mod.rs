//! The route surface: one axum `Router` served on both listeners.
//!
//! Every native route is registered through the
//! [`Routes`](ados_control_core::routes::table::Routes) builder in `register/`,
//! one file per domain. The builder records each registration in the native
//! route table as it adds it to the router, so the table the LAN-edge auth
//! consults ([`ados_control_core::routing`]) and the router that serves are one
//! list: a route cannot be served without being native, nor listed without being
//! served. Every other path goes to the fallback dispatch ([`non_native_fallback`]).
//!
//! Error bodies use the `{"detail": ...}` shapes clients parse on 4xx/5xx
//! ([`ados_control_core::routes::error`]), NOT the logd read-API's
//! `{"error": {...}}` envelope.

pub mod battery;
pub mod camera_config;
pub mod can;
pub mod config_rw;
pub mod config_schema;
pub mod dashboard;
pub mod dashboard_pin;
pub mod diag_storage;
pub mod diagnostics;
pub mod fc_identity;
pub mod fleet;
pub mod hls;
pub mod logs;
pub mod lora;
pub mod mac_adapters;
pub mod mac_pin;
pub mod mavlink_ports;
pub mod mavlink_ws;
pub mod mcp;
pub mod network_client_read;
pub mod observability;
pub mod pairing;
pub mod peer_backfill;
pub mod radio_adapter_role;
pub mod radio_adapters;
pub mod radio_fleet_apply;
pub mod reachable_addr;
pub mod relay_secret;
pub mod remote_access;
pub mod security_api_key;
pub mod sensing;
pub mod services;
pub mod signing;
pub mod signing_write;
pub mod static_ui;
pub mod status;
pub mod status_full;
pub mod swarm;
pub mod system;
pub mod system_resources;
pub mod video;
pub mod video_config_write;
pub mod video_profile;
pub mod video_snapshot;
pub mod video_status;
pub(crate) mod video_streams;
pub mod vision;
pub mod vision_detections;
pub mod vision_detector;
pub mod vision_upload;
pub mod wfb;
pub mod wfb_history;
pub mod wfb_local_bind;
pub mod wfb_pair_write;
pub mod wfb_write;
pub mod whep;
pub mod wire;

mod register;

#[cfg(test)]
mod api_schema_file;

use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Router;

use ados_control_core::proxy::{default_internal_socket, proxy_with_socket};
use ados_control_core::routes::detail;
use ados_control_core::routes::table::{NativeRoute, Routes};
use ados_control_core::routing::{self, RouteMode};

use crate::front::FrontState;

/// Every native route: the router (state not yet applied, no fallback) and the
/// table of what it registers. The HID writes are included only when
/// `hid_native` is set, because their daemons' sockets exist only then.
pub fn build(hid_native: bool) -> (Router<FrontState>, Vec<NativeRoute>) {
    register::register_all(Routes::new(), hid_native).into_parts()
}

/// The native route table alone, for the tools that enumerate the surface (the
/// `docs/api-surface.md` generator, the edge's own tests).
pub fn describe(include_hid: bool) -> Vec<NativeRoute> {
    build(include_hid).1
}

/// The full native route set as plain data, for the tools that enumerate it
/// rather than query it: the `docs/api-surface.md` generator and the CI check
/// that every client path literal resolves against a real route. The first field
/// is the HTTP method, or `WS` for a route that only answers a WebSocket upgrade.
/// It includes the hid-rust writes, which a hid-rust build serves.
pub fn native_route_table() -> Vec<(String, &'static str)> {
    describe(true)
        .into_iter()
        .map(|r| (r.label(), r.path))
        .collect()
}

/// Build the served Router for a given front state, and install its route table
/// as the one the LAN edge consults. The same Router is served on both edges;
/// the auth/rate-limit layer is added per edge by the serve loop.
///
/// Any path not registered here goes to [`non_native_fallback`].
pub fn build_router(state: FrontState, hid_native: bool) -> Router {
    let (router, table) = build(hid_native);
    routing::install(table);
    // The armed interlock and the visor interlock wrap the native routes and
    // the fallback alike, so they run before either. The visor layer is the
    // outer one: a flight action on a visor is refused whatever the armed state.
    router
        .fallback(non_native_fallback)
        .layer(axum::middleware::from_fn_with_state(
            crate::armed_guard::ArmedGuardState {
                app: state.app.clone(),
                vehicle: state.vehicle_armed.clone(),
            },
            crate::armed_guard::armed_guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.app.clone(),
            ados_control_core::vehicle_guard::vehicle_guard,
        ))
        // The ground-station gate (`gate::require_ground_station`) reads the
        // state from here: the route builder runs before the state exists.
        .layer(axum::Extension(state.app.clone()))
        .with_state(state)
}

/// The router fallback for every request that matches no native route,
/// dispatched on [`routing::classify`]: a permanent-Python path is forwarded to
/// the residual app (resolving the socket path from the environment per
/// request, so a unit override is honoured), `/hls/*` is relayed to mediamtx,
/// the operator UI is served from its bundles, and anything else is a
/// FastAPI-shaped 404 or 405.
pub async fn non_native_fallback(request: Request) -> Response {
    match routing::classify(request.method(), request.uri().path()) {
        RouteMode::Residual => proxy_with_socket(&default_internal_socket(), request).await,
        RouteMode::Hls => hls::proxy_hls(request).await,
        RouteMode::OperatorUi => static_ui::serve(request).await,
        RouteMode::Unrouted { other_method: true } => {
            detail(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
        }
        // A native template this node did not register (a profile-gated
        // route), or an API path nothing serves.
        RouteMode::Native
        | RouteMode::Unrouted {
            other_method: false,
        } => detail(StatusCode::NOT_FOUND, "Not Found"),
    }
}

#[cfg(test)]
#[path = "caller_tests.rs"]
mod caller_tests;

#[cfg(test)]
#[path = "router_tests.rs"]
mod router_tests;

#[cfg(test)]
#[path = "recording_route_tests.rs"]
mod recording_route_tests;

#[cfg(test)]
#[path = "gs_auto_pair_e2e.rs"]
mod gs_auto_pair_e2e;
