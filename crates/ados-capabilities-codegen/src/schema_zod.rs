//! JSON Schema → zod validators for the agent's REST wire types.
//!
//! The same subset and the same named types as [`crate::schema_ts`]: each
//! named type `T` there gets `export const TSchema: z.ZodType<T>` here. The
//! initializer is asserted to that type (`as unknown as`), not checked: with
//! some 300 route types the structural comparison of every zod output type
//! against its interface doubled the Mission Control typecheck's memory past
//! its heap. Both come from the same schema node through the same rules, and
//! this module's tests pin those rules. Every `$ref` goes through `z.lazy`,
//! which keeps declaration order irrelevant and recursion legal. Objects are
//! `.passthrough()`: a field a newer agent adds is kept, not rejected. The
//! output uses only the zod API that zod 3 and zod 4 share.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::schema_ts::{check_keywords, is_any, prop_key, ref_name, without_defs, ApiSchema};

/// The validator block for `schemas`: one `export const <Name>Schema` per
/// root and per definition, in the order [`crate::schema_ts`] emits types.
pub(crate) fn emit_zod_validators(schemas: &[ApiSchema<'_>]) -> String {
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
    format!(
        "export const {name}Schema: z.ZodType<{name}> = {} as unknown as z.ZodType<{name}>;\n",
        zod(&without_defs(node), file)
    )
}

/// The zod expression for one schema node.
fn zod(node: &Value, file: &str) -> String {
    let o = match node {
        Value::Bool(true) => return "z.unknown()".to_string(),
        Value::Bool(false) => return "z.never()".to_string(),
        Value::Object(o) => o,
        other => panic!("schema node {other} in {file} is not an object"),
    };
    check_keywords(o, file, true);
    if let Some(r) = o.get("$ref").and_then(Value::as_str) {
        return format!("z.lazy(() => {}Schema)", ref_name(r, file));
    }
    if let Some(all) = o.get("allOf") {
        match all.as_array().map(Vec::as_slice) {
            Some([single]) => return zod(single, file),
            _ => panic!("unsupported JSON Schema keyword allOf (more than one member) in {file}"),
        }
    }
    if let Some(c) = o.get("const") {
        return literal(c);
    }
    if let Some(values) = o.get("enum").and_then(Value::as_array) {
        if values.iter().all(Value::is_string) && !values.is_empty() {
            let items: Vec<String> = values.iter().map(Value::to_string).collect();
            return format!("z.enum([{}])", items.join(", "));
        }
        return union(values.iter().map(literal).collect());
    }
    if let Some(members) = o.get("anyOf").or_else(|| o.get("oneOf")) {
        let members = members
            .as_array()
            .unwrap_or_else(|| panic!("anyOf/oneOf in {file} is not an array"));
        return union(members.iter().map(|m| zod(m, file)).collect());
    }
    match o.get("type") {
        None => "z.unknown()".to_string(),
        Some(Value::String(t)) => primitive(t, o, file),
        Some(Value::Array(types)) => union(
            types
                .iter()
                .map(|t| primitive(t.as_str().expect("string type"), o, file))
                .collect(),
        ),
        Some(other) => panic!("type {other} in {file} is neither a string nor a list"),
    }
}

fn primitive(t: &str, o: &Map<String, Value>, file: &str) -> String {
    match t {
        "string" => "z.string()".to_string(),
        "integer" | "number" => "z.number()".to_string(),
        "boolean" => "z.boolean()".to_string(),
        "null" => "z.null()".to_string(),
        "array" => match o.get("items") {
            Some(items) => format!("z.array({})", zod(items, file)),
            None => "z.array(z.unknown())".to_string(),
        },
        "object" => object(o, file),
        other => panic!("unsupported JSON Schema type {other} in {file}"),
    }
}

fn object(o: &Map<String, Value>, file: &str) -> String {
    if let Some(props) = o.get("properties").and_then(Value::as_object) {
        let required: Vec<&str> = o
            .get("required")
            .and_then(Value::as_array)
            .map(|r| r.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let fields: Vec<String> = props
            .iter()
            .map(|(key, schema)| {
                let opt = if required.contains(&key.as_str()) {
                    ""
                } else {
                    ".optional()"
                };
                format!("{}: {}{opt}", prop_key(key), zod(schema, file))
            })
            .collect();
        return format!("z.object({{ {} }}).passthrough()", fields.join(", "));
    }
    match o.get("additionalProperties") {
        Some(Value::Bool(false)) => "z.object({})".to_string(),
        Some(extra) if !is_any(extra) => format!("z.record(z.string(), {})", zod(extra, file)),
        _ => "z.record(z.string(), z.unknown())".to_string(),
    }
}

fn union(members: Vec<String>) -> String {
    let mut seen: Vec<String> = Vec::new();
    for m in members {
        if !seen.contains(&m) {
            seen.push(m);
        }
    }
    match seen.as_slice() {
        [single] => single.clone(),
        _ => format!("z.union([{}])", seen.join(", ")),
    }
}

fn literal(v: &Value) -> String {
    match v {
        Value::Null => "z.null()".to_string(),
        Value::String(_) | Value::Number(_) | Value::Bool(_) => format!("z.literal({v})"),
        other => panic!("non-scalar enum/const value {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn objects_refs_unions_and_maps() {
        let schema = json!({
            "type": "object",
            "properties": {
                "a": {"type": "string"},
                "b": {"type": ["integer", "null"]},
                "c": {"anyOf": [{"$ref": "#/$defs/Leaf"}, {"type": "null"}]},
                "d": {"type": "array", "items": {"type": "string"}},
                "e": true,
                "f": {"type": "object", "additionalProperties": {"type": "string"}},
                "g": {"enum": ["x", "y"], "type": "string"},
                "h": {"oneOf": [{"const": "on", "type": "string"}, {"const": "off", "type": "string"}]},
                "kebab-key": {"const": 3}
            },
            "required": ["a", "b"],
            "$defs": {"Leaf": {"type": "object", "properties": {"z": {"type": "boolean"}}, "required": ["z"]}}
        });
        let out = emit_zod_validators(&[ApiSchema {
            file: "t.json",
            root: "Root",
            schema: &schema,
        }]);
        assert_eq!(
            out,
            "\nexport const RootSchema: z.ZodType<Root> = z.object({ a: z.string(), \
             b: z.union([z.number(), z.null()]), c: z.union([z.lazy(() => LeafSchema), z.null()]).optional(), \
             d: z.array(z.string()).optional(), e: z.unknown().optional(), \
             f: z.record(z.string(), z.string()).optional(), g: z.enum([\"x\", \"y\"]).optional(), \
             h: z.union([z.literal(\"on\"), z.literal(\"off\")]).optional(), \
             \"kebab-key\": z.literal(3).optional() }).passthrough() as unknown as z.ZodType<Root>;\n\
             \nexport const LeafSchema: z.ZodType<Leaf> = z.object({ z: z.boolean() }).passthrough() as unknown as z.ZodType<Leaf>;\n"
        );
    }
}
