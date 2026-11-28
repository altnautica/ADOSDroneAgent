//! The profile gate. A route that serves one node profile answers every other
//! profile with `404 E_PROFILE_MISMATCH` (see [`crate::routes::error`]), so a
//! client tells "wrong profile" apart from "endpoint missing".
//!
//! The ground-station surface applies [`require_ground_station`] once, as a
//! route layer over its registration (`register/ground_station.rs`,
//! `register/hid.rs`); a handler under it does not check the profile again.
//! A route that gates differently (a panel profile, the inverse gate, a WebSocket
//! that closes with a frame) calls [`is_ground_station`] itself.

use axum::extract::{Extension, Request};
use axum::middleware::Next;
use axum::response::Response;

use crate::profile::current_profile_and_role_at;
use crate::routes::error::profile_mismatch;
use crate::state::AppState;

/// True when the node resolves to the ground-station profile: the configured
/// `agent.profile`, or for `auto` the on-disk profile and role sentinels. Reads
/// the cached config snapshot, so a request costs no YAML parse.
pub fn is_ground_station(state: &AppState) -> bool {
    let cfg = crate::config::PairingConfig::cached(&state.pairing_paths.config);
    let (profile, _role) = current_profile_and_role_at(
        &cfg.agent.profile,
        &state.pairing_paths.profile_conf,
        &state.pairing_paths.mesh_role,
    );
    profile == "ground-station"
}

/// Route-layer middleware: pass a request on a ground station, answer
/// `404 E_PROFILE_MISMATCH` on any other profile. The route builder holds no
/// state, so the served router carries the [`AppState`] as a request extension
/// ([`crate::routes::build_router`]) for this layer to read.
pub async fn require_ground_station(
    Extension(state): Extension<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if is_ground_station(&state) {
        next.run(request).await
    } else {
        profile_mismatch()
    }
}
