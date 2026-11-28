//! The error bodies the native front answers with. Clients parse these, so the
//! three shapes are wire contract:
//!
//! - [`ApiError::Detail`]: `{"detail": "<message>"}`, the plain form most routes
//!   use.
//! - [`ApiError::Coded`]: `{"detail": {"error": {"code": "...", "message": "...",
//!   ...}}}`, the error object the ground-station, PIC, Wi-Fi and pairing routes
//!   use. `message` and any extra keys are optional.
//! - [`ApiError::Flat`]: `{"detail": {"error": "<code>", ...}}`, the form the WFB
//!   write routes use.
//!
//! Every handler builds its error through this type (or the helpers below), so a
//! body shape is defined once.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

/// One error response.
#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    /// `{"detail": "<message>"}`.
    Detail(StatusCode, String),
    /// `{"detail": {"error": {<fields>}}}`; `fields` carries `code` and, when
    /// set, `message` and any extra keys.
    Coded {
        status: StatusCode,
        fields: Map<String, Value>,
    },
    /// `{"detail": {"error": "<code>", <fields>}}`.
    Flat {
        status: StatusCode,
        code: String,
        fields: Map<String, Value>,
    },
}

impl ApiError {
    /// The plain `{"detail": message}` error.
    pub fn detail(status: StatusCode, message: impl Into<String>) -> Self {
        Self::Detail(status, message.into())
    }

    /// The error-object form with only its `code`.
    pub fn coded(status: StatusCode, code: impl Into<String>) -> Self {
        let mut fields = Map::new();
        fields.insert("code".into(), Value::String(code.into()));
        Self::Coded { status, fields }
    }

    /// The flat form: `error` is the code string itself.
    pub fn flat(status: StatusCode, code: impl Into<String>) -> Self {
        Self::Flat {
            status,
            code: code.into(),
            fields: Map::new(),
        }
    }

    /// Add the human-readable `message`.
    pub fn message(self, message: impl Into<String>) -> Self {
        self.with("message", Value::String(message.into()))
    }

    /// Add one extra key beside the code (a hint, a required role, a bound).
    /// A [`ApiError::Detail`] carries no keys and is returned unchanged.
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        match &mut self {
            Self::Detail(..) => {}
            Self::Coded { fields, .. } | Self::Flat { fields, .. } => {
                fields.insert(key.to_owned(), value.into());
            }
        }
        self
    }

    /// The HTTP status this error answers with.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Detail(status, _) | Self::Coded { status, .. } | Self::Flat { status, .. } => {
                *status
            }
        }
    }

    /// The JSON body.
    pub fn body(&self) -> Value {
        match self {
            Self::Detail(_, message) => json!({ "detail": message }),
            Self::Coded { fields, .. } => json!({ "detail": { "error": fields } }),
            Self::Flat { code, fields, .. } => {
                let mut detail = fields.clone();
                detail.insert("error".into(), Value::String(code.clone()));
                json!({ "detail": detail })
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status(), Json(self.body())).into_response()
    }
}

/// `{"detail": {"error": {"code": code, "message": message}}}`.
pub fn coded(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    ApiError::coded(status, code)
        .message(message)
        .into_response()
}

/// `{"detail": {"error": {"code": code}}}`.
pub fn code_only(status: StatusCode, code: &str) -> Response {
    ApiError::coded(status, code).into_response()
}

/// `{"detail": {"error": <error>}}` for a caller holding the error object as a
/// JSON value. A non-object value is carried as the flat form's code when it is
/// a string, and verbatim otherwise.
pub fn nested(status: StatusCode, error: Value) -> Response {
    match error {
        Value::Object(fields) => ApiError::Coded { status, fields }.into_response(),
        Value::String(code) => ApiError::flat(status, code).into_response(),
        other => (status, Json(json!({ "detail": { "error": other } }))).into_response(),
    }
}

/// The `404 E_PROFILE_MISMATCH` a route answers on a node whose profile it does
/// not serve.
pub fn profile_mismatch() -> Response {
    code_only(StatusCode::NOT_FOUND, "E_PROFILE_MISMATCH")
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
