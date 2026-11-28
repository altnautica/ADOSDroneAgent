//! Small response bodies shared by several native routes, and the test check
//! that a typed body keeps the wire bytes the routes answered with before they
//! were typed.
//!
//! The routes used to build their bodies with `json!`, whose object keys
//! serialize sorted (this workspace does not enable serde_json's
//! `preserve_order`). A typed body therefore declares its fields in sorted key
//! order; [`assert_sorted_wire`] proves it for a value.

use schemars::JsonSchema;
use serde::Serialize;

/// The `{"ok": true}` acknowledgement of a write that has nothing else to say.
#[derive(Debug, Clone, Copy, Serialize, JsonSchema)]
pub struct OkAck {
    pub ok: bool,
}

impl OkAck {
    pub const TRUE: Self = Self { ok: true };
}

/// Assert that `body` serializes with every object's keys in sorted order,
/// which is the byte form a `json!` body with the same keys and values had.
#[cfg(test)]
pub(crate) fn assert_sorted_wire<T: Serialize>(body: &T) {
    let typed = serde_json::to_string(body).expect("serialize typed body");
    let value = serde_json::to_value(body).expect("typed body to value");
    let sorted = serde_json::to_string(&value).expect("serialize value");
    assert_eq!(
        typed, sorted,
        "typed body keys are not in sorted wire order"
    );
}
