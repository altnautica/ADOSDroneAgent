//! JSON Schema → Kotlin `@Serializable` data classes for the Android app.
//!
//! The same subset and the same named types as [`crate::schema_ts`]. A named
//! object becomes a data class whose properties keep the wire key through
//! `@SerialName` when the Kotlin name differs. A required non-null property
//! has no default; every other property is nullable and defaults to `null`,
//! so an omitted reading stays absent. Integers are `Long`, numbers `Double`.
//! String enums and string-constant unions stay `String` (a new value from a
//! newer agent must not fail decoding). Any other union, an open object and
//! an untyped value fall back to `JsonElement` / `JsonObject`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::schema_ts::{check_keywords, has_union, is_any, ref_name, without_defs, ApiSchema};

/// Kotlin's hard keywords, escaped with backticks when a property uses one.
const KEYWORDS: &[&str] = &[
    "as",
    "break",
    "class",
    "continue",
    "do",
    "else",
    "false",
    "for",
    "fun",
    "if",
    "in",
    "interface",
    "is",
    "null",
    "object",
    "package",
    "return",
    "super",
    "this",
    "throw",
    "true",
    "try",
    "typealias",
    "typeof",
    "val",
    "var",
    "when",
    "while",
];

/// The declarations for `schemas`: one per root and per definition.
pub(crate) fn emit_kotlin_models(schemas: &[ApiSchema<'_>]) -> String {
    let mut roots = Vec::new();
    let mut defs: BTreeMap<String, String> = BTreeMap::new();
    for s in schemas {
        roots.push(named(s.root, s.schema, s.file));
        for key in ["$defs", "definitions"] {
            if let Some(found) = s.schema.get(key).and_then(Value::as_object) {
                // A type that is also a route's root is emitted once, as that root.
                for (name, node) in found
                    .iter()
                    .filter(|(n, _)| !schemas.iter().any(|r| r.root == *n))
                {
                    defs.insert(name.clone(), named(name, node, s.file));
                }
            }
        }
    }
    let mut out = String::new();
    for block in roots.iter().chain(defs.values()) {
        out.push('\n');
        out.push_str(block);
    }
    out
}

fn named(name: &str, node: &Value, file: &str) -> String {
    let obj = node.as_object();
    let props = obj
        .and_then(|o| o.get("properties"))
        .and_then(Value::as_object);
    let mut out = doc(node);
    match (obj, props) {
        (Some(o), Some(props)) if !has_union(o) => {
            out.push_str(&format!("@Serializable\ndata class {name}(\n"));
            for line in members(o, props, file) {
                out.push_str(&format!("    {line},\n"));
            }
            out.push_str(")\n");
        }
        _ => {
            let (ty, _) = use_type(&without_defs(node), file);
            out.push_str(&format!("typealias {name} = {ty}\n"));
        }
    }
    out
}

/// A KDoc block from the node's `description`, or nothing.
fn doc(node: &Value) -> String {
    match node.get("description").and_then(Value::as_str) {
        Some(d) => {
            let lines: Vec<String> = d
                .replace("*/", "* /")
                .lines()
                .map(|l| format!(" * {l}").trim_end().to_string())
                .collect();
            format!("/**\n{}\n */\n", lines.join("\n"))
        }
        None => String::new(),
    }
}

fn members(o: &Map<String, Value>, props: &Map<String, Value>, file: &str) -> Vec<String> {
    let required: Vec<&str> = o
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    props
        .iter()
        .map(|(key, schema)| {
            let (ty, nullable) = use_type(schema, file);
            let name = kotlin_name(key);
            let serial = if name.trim_matches('`') == key {
                String::new()
            } else {
                format!("@SerialName(\"{key}\") ")
            };
            if required.contains(&key.as_str()) && !nullable {
                format!("{serial}val {name}: {ty}")
            } else {
                format!("{serial}val {name}: {ty}? = null")
            }
        })
        .collect()
}

/// `snake_case` / `kebab-case` → `camelCase`, keyword-escaped.
fn kotlin_name(key: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in key.chars() {
        if c == '_' || c == '-' || c == '.' {
            upper = !out.is_empty();
        } else if upper {
            out.push(c.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    if KEYWORDS.contains(&out.as_str()) {
        format!("`{out}`")
    } else {
        out
    }
}

/// The Kotlin type of one node and whether it admits `null`.
fn kotlin_type(node: &Value, file: &str) -> (String, bool) {
    let o = match node {
        Value::Bool(true) => return ("JsonElement".to_string(), true),
        Value::Bool(false) => return ("Nothing".to_string(), false),
        Value::Object(o) => o,
        other => panic!("schema node {other} in {file} is not an object"),
    };
    check_keywords(o, file, true);
    if let Some(r) = o.get("$ref").and_then(Value::as_str) {
        return (ref_name(r, file), false);
    }
    if let Some(all) = o.get("allOf") {
        match all.as_array().map(Vec::as_slice) {
            Some([single]) => return kotlin_type(single, file),
            _ => panic!("unsupported JSON Schema keyword allOf (more than one member) in {file}"),
        }
    }
    if let Some(c) = o.get("const") {
        return (scalar_type(std::slice::from_ref(c)), c.is_null());
    }
    if let Some(values) = o.get("enum").and_then(Value::as_array) {
        return (scalar_type(values), values.iter().any(Value::is_null));
    }
    if let Some(members) = o.get("anyOf").or_else(|| o.get("oneOf")) {
        let members = members
            .as_array()
            .unwrap_or_else(|| panic!("anyOf/oneOf in {file} is not an array"));
        let mut nullable = false;
        let mut types: Vec<String> = Vec::new();
        for m in members {
            let (t, n) = kotlin_type(m, file);
            nullable |= n;
            if !types.contains(&t) {
                types.push(t);
            }
        }
        types.retain(|t| t != "NullType");
        return match types.as_slice() {
            [single] => (single.clone(), nullable),
            [] => ("JsonElement".to_string(), true),
            _ => ("JsonElement".to_string(), true),
        };
    }
    match o.get("type") {
        None => ("JsonElement".to_string(), true),
        Some(Value::String(t)) => primitive(t, o, file),
        Some(Value::Array(types)) => {
            let nullable = types.iter().any(|t| t == "null");
            let rest: Vec<&str> = types
                .iter()
                .filter_map(Value::as_str)
                .filter(|t| *t != "null")
                .collect();
            match rest.as_slice() {
                [single] => (primitive(single, o, file).0, nullable),
                _ => ("JsonElement".to_string(), true),
            }
        }
        Some(other) => panic!("type {other} in {file} is neither a string nor a list"),
    }
}

/// [`kotlin_type`] at a use site (a property, an alias, an item or map
/// value): a value that is always null has no Kotlin type of its own and
/// reads as a nullable `JsonElement`. Inside a union the `NullType` marker
/// stays, so `X | null` collapses to `X?`.
fn use_type(node: &Value, file: &str) -> (String, bool) {
    match kotlin_type(node, file) {
        (t, _) if t == "NullType" => ("JsonElement".to_string(), true),
        other => other,
    }
}

/// The type of a scalar literal set: `String`, `Long`, `Double`, `Boolean`,
/// or `JsonElement` for a mix.
fn scalar_type(values: &[Value]) -> String {
    let kinds: Vec<&str> = values
        .iter()
        .filter(|v| !v.is_null())
        .map(|v| match v {
            Value::String(_) => "String",
            Value::Bool(_) => "Boolean",
            Value::Number(n) if n.is_i64() || n.is_u64() => "Long",
            Value::Number(_) => "Double",
            _ => "JsonElement",
        })
        .collect();
    match kinds.first() {
        Some(first) if kinds.iter().all(|k| k == first) => first.to_string(),
        None => "NullType".to_string(),
        _ => "JsonElement".to_string(),
    }
}

fn primitive(t: &str, o: &Map<String, Value>, file: &str) -> (String, bool) {
    let ty = match t {
        "string" => "String".to_string(),
        "integer" => "Long".to_string(),
        "number" => "Double".to_string(),
        "boolean" => "Boolean".to_string(),
        "null" => return ("NullType".to_string(), true),
        "array" => match o.get("items") {
            Some(items) => {
                let (item, nullable) = use_type(items, file);
                let q = if nullable { "?" } else { "" };
                format!("List<{item}{q}>")
            }
            None => "List<JsonElement>".to_string(),
        },
        "object" => {
            if o.contains_key("properties") {
                "JsonObject".to_string()
            } else {
                match o.get("additionalProperties") {
                    Some(extra) if !is_any(extra) && extra.as_bool() != Some(false) => {
                        let (v, nullable) = use_type(extra, file);
                        let q = if nullable { "?" } else { "" };
                        format!("Map<String, {v}{q}>")
                    }
                    _ => "JsonObject".to_string(),
                }
            }
        }
        other => panic!("unsupported JSON Schema type {other} in {file}"),
    };
    (ty, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn data_classes_with_serial_names_and_nullable_defaults() {
        let schema = json!({
            "description": "A root.",
            "type": "object",
            "properties": {
                "api_version": {"type": "string"},
                "count": {"type": ["integer", "null"]},
                "leaf": {"anyOf": [{"$ref": "#/$defs/Leaf"}, {"type": "null"}]},
                "tags": {"type": "array", "items": {"type": "string"}},
                "raw": true,
                "map": {"type": "object", "additionalProperties": {"type": "number"}},
                "mode": {"oneOf": [{"const": "on", "type": "string"}, {"const": "off", "type": "string"}]},
                "object": {"type": "boolean"}
            },
            "required": ["api_version", "count", "tags"],
            "$defs": {
                "Leaf": {"type": "object", "properties": {"z": {"type": "boolean"}}, "required": ["z"]},
                "State": {"enum": ["a", "b"], "type": "string"}
            }
        });
        let out = emit_kotlin_models(&[ApiSchema {
            file: "t.json",
            root: "Root",
            schema: &schema,
        }]);
        assert_eq!(
            out,
            "\n/**\n * A root.\n */\n@Serializable\ndata class Root(\n    \
             @SerialName(\"api_version\") val apiVersion: String,\n    \
             val count: Long? = null,\n    val leaf: Leaf? = null,\n    \
             val map: Map<String, Double>? = null,\n    val mode: String? = null,\n    \
             val `object`: Boolean? = null,\n    val raw: JsonElement? = null,\n    \
             val tags: List<String>,\n)\n\
             \n@Serializable\ndata class Leaf(\n    val z: Boolean,\n)\n\
             \ntypealias State = String\n"
        );
    }
}
