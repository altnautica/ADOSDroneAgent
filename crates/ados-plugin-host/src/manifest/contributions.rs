//! Conformance rules for the typed contribution entries: MCP tools on either
//! half and the UI slot an iframe contribution mounts into. Both agree with
//! the schema-source model (`McpTool` and `GcsContributes._validate_slots`).

use serde_norway::Value;

use crate::errors::ManifestError;

const TOOL: &[&str] = &[
    "name",
    "title",
    "description",
    "safety_class",
    "inputSchema",
];

/// The MCP scope a tool needs; `flight_action` is the one flight spelling.
pub(super) const SAFETY_CLASSES: &[&str] = &[
    "read",
    "secret_read",
    "safe_write",
    "admin",
    "flight_action",
    "destructive",
];

/// The GCS contribution lists whose entries may name a `slot`.
pub(super) const SLOTTED: &[&str] = &["panels", "overlays", "notifications"];

fn tool_name_ok(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

/// One `tools[]` entry: known keys, a `[a-z][a-z0-9_.-]{0,63}` name, a known
/// safety class, string title/description and a mapping `inputSchema`.
pub(super) fn tool(field: &str, item: &Value) -> Result<(), ManifestError> {
    let Some(map) = item.as_mapping() else {
        return Err(ManifestError(format!("{field} entries must be objects")));
    };
    for key in map.keys() {
        if !key.as_str().is_some_and(|k| TOOL.contains(&k)) {
            return Err(ManifestError(format!(
                "{field}[] has an unknown field {key:?}"
            )));
        }
    }
    if !item
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(tool_name_ok)
    {
        return Err(ManifestError(format!(
            "{field}[].name must be 1-64 of [a-z0-9_.-], starting with a letter"
        )));
    }
    if !item
        .get("safety_class")
        .and_then(Value::as_str)
        .is_some_and(|c| SAFETY_CLASSES.contains(&c))
    {
        return Err(ManifestError(format!(
            "{field}[].safety_class must be one of {SAFETY_CLASSES:?}"
        )));
    }
    for key in ["title", "description"] {
        if item
            .get(key)
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            return Err(ManifestError(format!("{field}[].{key} must be a string")));
        }
    }
    if item
        .get("inputSchema")
        .is_some_and(|v| !v.is_null() && !v.is_mapping())
    {
        return Err(ManifestError(format!(
            "{field}[].inputSchema must be an object"
        )));
    }
    Ok(())
}

/// A declared `slot` names one the host can mount.
pub(super) fn slot(field: &str, item: &Value) -> Result<(), ManifestError> {
    match item.get("slot").filter(|v| !v.is_null()) {
        None => Ok(()),
        Some(v) if v.as_str().is_some_and(ados_protocol::slots::is_known_slot) => Ok(()),
        Some(v) => Err(ManifestError(format!(
            "{field}[].slot {v:?} is not a host slot"
        ))),
    }
}
