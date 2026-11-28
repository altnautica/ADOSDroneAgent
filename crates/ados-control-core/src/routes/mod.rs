//! The route seams every domain crate shares: the route-table builder, the error
//! bodies, the profile gate, the WebSocket handshake and keepalive, and the
//! WebSocket-ticket mint.
//!
//! Error bodies use the `{"detail": ...}` shapes clients parse on 4xx/5xx
//! ([`error`]), NOT the logd read-API's `{"error": {...}}` envelope. The proxy
//! fallback and the [`detail`] helper enforce that everywhere on this surface.

pub mod api_schema;
pub mod error;
pub mod gate;
pub mod table;
pub mod ws;
pub mod ws_ticket;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

/// Build the plain error response: `(status, {"detail": message})`. Every
/// 4xx/5xx on this surface goes through this so the body shape never drifts to
/// the logd `{"error":{...}}` envelope.
pub fn detail(status: StatusCode, message: impl Into<String>) -> Response {
    error::ApiError::detail(status, message).into_response()
}
