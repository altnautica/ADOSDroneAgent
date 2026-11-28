//! The ground-station domain of the agent's HTTP front (`ados-control`).
//!
//! It carries the `/api/v1/ground-station/*` routes ([`routes`]), their
//! registration into the shared native route table ([`register`]), the fleet
//! reconcilers a ground station runs ([`tasks`]) and the linked-peer window
//! the status fold and the fleet reconcilers share ([`linked_peers`]). The
//! handlers read [`AppState`](ados_control_core::state::AppState) through
//! axum's `FromRef`, so the front composes them over its own state type.

pub mod linked_peers;
pub mod register;
pub mod routes;
pub mod tasks;
