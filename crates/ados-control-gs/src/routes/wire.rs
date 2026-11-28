//! The answer type every ground-station handler shares.

use axum::response::Response;
use axum::Json;

/// A handler's answer: the declared body, or the finished error response.
pub type Reply<T> = Result<Json<T>, Response>;
