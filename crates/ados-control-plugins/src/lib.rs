//! The plugin domain of the agent's HTTP front (`ados-control`): the
//! `/api/plugins/*` routes ([`routes`]) and their registration into the shared
//! native route table ([`register`]).
//!
//! This is the only part of the front that links the plugin host. Its handlers
//! read [`PluginsState`](routes::plugins_lifecycle::PluginsState) (the shared app state plus the plugin lifecycle) and
//! [`AppState`] through axum's `FromRef`, so the front composes them over its
//! own state type.

use axum::extract::FromRef;

use ados_control_core::state::AppState;

pub mod register;
pub mod routes;

use routes::plugins_lifecycle::PluginsState;

impl FromRef<PluginsState> for AppState {
    fn from_ref(state: &PluginsState) -> Self {
        state.app.clone()
    }
}
