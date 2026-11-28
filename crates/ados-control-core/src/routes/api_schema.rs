//! The wire types a native route declares, read from its handler's signature.
//!
//! A route registered through a `*_typed` method of
//! [`Routes`](super::table::Routes) records the JSON body it accepts (a
//! trailing `Json<T>` extractor) and the JSON body it answers with (a
//! `Json<T>` return, possibly inside a `Result` or after a status code). The
//! types come from the handler itself, so the record cannot disagree with what
//! the handler parses and serializes. `schemas/api/routes.json` and the
//! per-type schemas beside it are written from these records, and
//! `ados-capabilities-codegen` turns them into the client types.
//!
//! A handler that answers with `Json<serde_json::Value>` or a hand-built
//! `Response` declares no response type: its body is an open JSON value.

use std::borrow::Cow;
use std::fmt;
use std::future::Future;

use axum::body::Bytes;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, Path, Query, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::{Extension, Json};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema};

/// One JSON type on the wire: its schema name and its root schema, generated
/// on demand (route registration never builds a schema).
#[derive(Clone, Copy)]
pub struct WireType {
    name: fn() -> Cow<'static, str>,
    root: fn() -> Schema,
}

impl WireType {
    /// A body the agent serializes: optional-and-skipped fields are not
    /// required, a nullable field is required and nullable.
    pub fn response<T: JsonSchema>() -> Self {
        Self {
            name: T::schema_name,
            root: root_schema::<T, true>,
        }
    }

    /// A body the agent deserializes: a field with a default may be omitted.
    pub fn request<T: JsonSchema>() -> Self {
        Self {
            name: T::schema_name,
            root: root_schema::<T, false>,
        }
    }

    /// The schema name, which is also the generated client type's name.
    pub fn name(&self) -> Cow<'static, str> {
        (self.name)()
    }

    /// The root schema, with every nested type under `$defs`.
    pub fn root_schema(&self) -> Schema {
        (self.root)()
    }

    /// Whether the schema declares no shape: any value (`serde_json::Value`)
    /// or a map of any values (`serde_json::Map`). Such a body is an open JSON
    /// value, not a declared type.
    pub fn is_open(&self) -> bool {
        let schema = self.root_schema();
        if schema.as_bool() == Some(true) {
            return true;
        }
        let Some(o) = schema.as_object() else {
            return false;
        };
        let any_extra = o.get("additionalProperties").is_some_and(|a| {
            a.as_bool() == Some(true) || a.as_object().is_some_and(|m| m.is_empty())
        });
        let any_map = o.get("type").and_then(|t| t.as_str()) == Some("object")
            && any_extra
            && !o.contains_key("properties");
        any_map
            || o.keys()
                .all(|k| matches!(k.as_str(), "$schema" | "title" | "description"))
    }
}

fn root_schema<T: JsonSchema, const SERIALIZE: bool>() -> Schema {
    let settings = SchemaSettings::draft2020_12();
    let settings = if SERIALIZE {
        settings.for_serialize()
    } else {
        settings.for_deserialize()
    };
    settings.into_generator().into_root_schema_for::<T>()
}

impl PartialEq for WireType {
    fn eq(&self, other: &Self) -> bool {
        self.name() == other.name()
    }
}

impl Eq for WireType {}

impl fmt::Debug for WireType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

/// A handler return type and the JSON body it declares.
pub trait ApiResponse {
    fn wire() -> Option<WireType>;
}

impl<T: JsonSchema> ApiResponse for Json<T> {
    fn wire() -> Option<WireType> {
        Some(WireType::response::<T>())
    }
}

/// A hand-built response declares no body type.
impl ApiResponse for Response {
    fn wire() -> Option<WireType> {
        None
    }
}

/// The success arm is the declared body; error bodies are the shared
/// `{"detail": ...}` shapes.
impl<A: ApiResponse, E> ApiResponse for Result<A, E> {
    fn wire() -> Option<WireType> {
        A::wire()
    }
}

impl<A: ApiResponse> ApiResponse for (StatusCode, A) {
    fn wire() -> Option<WireType> {
        A::wire()
    }
}

/// A handler's last argument and the JSON request body it extracts, if any.
/// Axum takes the body with the last extractor, so only that one is asked.
pub trait ApiBody {
    fn wire() -> Option<WireType>;
}

impl<T: JsonSchema> ApiBody for Json<T> {
    fn wire() -> Option<WireType> {
        Some(WireType::request::<T>())
    }
}

/// An optional or rejection-handled JSON body is still that body.
impl<T: JsonSchema> ApiBody for Option<Json<T>> {
    fn wire() -> Option<WireType> {
        Some(WireType::request::<T>())
    }
}

impl<T: JsonSchema, R> ApiBody for Result<Json<T>, R> {
    fn wire() -> Option<WireType> {
        Some(WireType::request::<T>())
    }
}

macro_rules! no_body {
    ($($ty:ty),* $(,)?) => {
        $(impl ApiBody for $ty {
            fn wire() -> Option<WireType> {
                None
            }
        })*
    };
}

macro_rules! no_body_generic {
    ($($ty:ident),* $(,)?) => {
        $(impl<T> ApiBody for $ty<T> {
            fn wire() -> Option<WireType> {
                None
            }
        })*
        $(impl<T> ApiBody for Option<$ty<T>> {
            fn wire() -> Option<WireType> {
                None
            }
        })*
    };
}

no_body!(
    (),
    HeaderMap,
    Bytes,
    String,
    Request,
    Uri,
    RawQuery,
    WebSocketUpgrade
);
no_body_generic!(State, Path, Query, Extension, ConnectInfo);

/// A handler function and the wire types its signature declares. `M` is the
/// argument tuple, which a function item fixes, so it is always inferred.
pub trait ApiHandler<M> {
    fn request() -> Option<WireType>;
    fn response() -> Option<WireType>;
}

impl<F, Fut> ApiHandler<()> for F
where
    F: FnOnce() -> Fut,
    Fut: Future,
    Fut::Output: ApiResponse,
{
    fn request() -> Option<WireType> {
        None
    }

    fn response() -> Option<WireType> {
        <Fut::Output as ApiResponse>::wire()
    }
}

macro_rules! api_handler {
    ($($ty:ident),*; $last:ident) => {
        impl<F, Fut, $($ty,)* $last> ApiHandler<($($ty,)* $last,)> for F
        where
            F: FnOnce($($ty,)* $last) -> Fut,
            Fut: Future,
            Fut::Output: ApiResponse,
            $last: ApiBody,
        {
            fn request() -> Option<WireType> {
                <$last as ApiBody>::wire()
            }

            fn response() -> Option<WireType> {
                <Fut::Output as ApiResponse>::wire()
            }
        }
    };
}

api_handler!(; T1);
api_handler!(T1; T2);
api_handler!(T1, T2; T3);
api_handler!(T1, T2, T3; T4);
api_handler!(T1, T2, T3, T4; T5);
api_handler!(T1, T2, T3, T4, T5; T6);
api_handler!(T1, T2, T3, T4, T5, T6; T7);
api_handler!(T1, T2, T3, T4, T5, T6, T7; T8);

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    #[derive(Serialize, JsonSchema)]
    struct Answer {
        ok: bool,
    }

    #[derive(Deserialize, JsonSchema)]
    struct Ask {
        #[serde(default)]
        #[allow(dead_code)]
        n: u32,
    }

    async fn typed(_s: State<()>, _b: Json<Ask>) -> Json<Answer> {
        Json(Answer { ok: true })
    }

    async fn open() -> Json<Value> {
        Json(Value::Null)
    }

    #[allow(clippy::result_large_err)]
    async fn fallible(_p: Path<String>) -> Result<Json<Answer>, Response> {
        Ok(Json(Answer { ok: true }))
    }

    fn wires<M, H: ApiHandler<M>>(_h: H) -> (Option<WireType>, Option<WireType>) {
        (H::request(), H::response())
    }

    #[test]
    fn the_signature_names_the_body_and_the_answer() {
        let (req, resp) = wires(typed);
        assert_eq!(req.unwrap().name(), "Ask");
        assert_eq!(resp.unwrap().name(), "Answer");
        let (req, resp) = wires(fallible);
        assert!(req.is_none());
        assert_eq!(resp.unwrap().name(), "Answer");
    }

    #[test]
    fn an_open_value_is_not_a_declared_type() {
        let (_, resp) = wires(open);
        assert!(resp.unwrap().is_open());
        let (req, _) = wires(typed);
        assert!(!req.unwrap().is_open());
    }

    #[test]
    fn a_defaulted_request_field_is_optional() {
        let schema = WireType::request::<Ask>().root_schema();
        assert!(schema.get("required").is_none());
    }
}
