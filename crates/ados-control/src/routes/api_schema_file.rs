//! Keeps `schemas/api/routes.json` and the per-type route schemas beside it in
//! step with the native route table.
//!
//! `routes.json` lists every native route (method, path, WebSocket flag) with
//! the request and response type its handler declares (`null` when the body is
//! an open JSON value or there is none), plus the schema file of each named
//! type. `ados-capabilities-codegen` turns these files into the client types,
//! validators and the `AGENT_ROUTES` table. Regenerate with
//! `ADOS_BLESS_SCHEMAS=1 cargo test -p ados-control api_schema_files`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ados_control_core::routes::api_schema::WireType;
use serde_json::{json, Value};

use super::describe;

/// Schema files in `schemas/api/` that other producers own (the cloud
/// heartbeat test and the residual app's emitter), never written here.
const FOREIGN: &[&str] = &["heartbeat.schema.json", "setup-status.schema.json"];

/// `StatusFull` -> `status-full.schema.json`.
fn file_name(type_name: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = type_name.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                out.push('-');
            }
        }
        out.push(c.to_ascii_lowercase());
    }
    format!("{out}.schema.json")
}

fn render(v: &Value) -> String {
    serde_json::to_string_pretty(v).expect("schema serializes") + "\n"
}

/// Every file this test owns, by name, with its expected content.
fn expected_files() -> BTreeMap<String, String> {
    let mut types: BTreeMap<String, (WireType, String)> = BTreeMap::new();
    let mut declared = |wire: Option<WireType>, what: &str| -> Value {
        let Some(wire) = wire.filter(|w| !w.is_open()) else {
            return Value::Null;
        };
        let name = wire.name().into_owned();
        let body = render(&serde_json::to_value(wire.root_schema()).expect("schema value"));
        if let Some((_, prev)) = types.get(&name) {
            assert_eq!(
                prev, &body,
                "two different {what} schemas are named {name}; rename one with #[schemars(rename)]"
            );
        }
        types.insert(name.clone(), (wire, body));
        Value::String(name)
    };
    let mut routes: Vec<Value> = describe(true)
        .into_iter()
        .map(|r| {
            json!({
                "method": r.label(),
                "path": r.path,
                "request": declared(r.request, "request"),
                "response": declared(r.response, "response"),
            })
        })
        .collect();
    routes.sort_by(|a, b| {
        (a["path"].as_str(), a["method"].as_str()).cmp(&(b["path"].as_str(), b["method"].as_str()))
    });
    let schemas: serde_json::Map<String, Value> = types
        .keys()
        .map(|name| (name.clone(), Value::String(file_name(name))))
        .collect();
    let mut files: BTreeMap<String, String> = types
        .iter()
        .map(|(name, (_, body))| (file_name(name), body.clone()))
        .collect();
    files.insert(
        "routes.json".to_string(),
        render(&json!({ "schemas": schemas, "routes": routes })),
    );
    files
}

fn schema_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schemas/api")
}

/// The files in `dir` this test owns: everything but the foreign schemas.
fn owned_on_disk(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".json") && !FOREIGN.contains(&n.as_str()))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn api_schema_files_are_current() {
    let dir = schema_dir();
    let expected = expected_files();
    let stale: Vec<String> = owned_on_disk(&dir)
        .into_iter()
        .filter(|n| !expected.contains_key(n))
        .collect();
    let drifted: Vec<&String> = expected
        .iter()
        .filter(|(name, body)| std::fs::read_to_string(dir.join(name)).ok().as_ref() != Some(*body))
        .map(|(name, _)| name)
        .collect();
    if stale.is_empty() && drifted.is_empty() {
        return;
    }
    if std::env::var("ADOS_BLESS_SCHEMAS").as_deref() == Ok("1") {
        std::fs::create_dir_all(&dir).expect("create schema dir");
        for name in &stale {
            std::fs::remove_file(dir.join(name)).expect("remove stale schema");
        }
        for (name, body) in &expected {
            std::fs::write(dir.join(name), body).expect("write schema");
        }
        return;
    }
    panic!(
        "schemas/api is out of date with the native route table (drifted: {drifted:?}, \
         stale: {stale:?}); run ADOS_BLESS_SCHEMAS=1 cargo test -p ados-control api_schema_files"
    );
}

#[test]
fn schema_file_names_are_kebab_case() {
    assert_eq!(file_name("StatusFull"), "status-full.schema.json");
    assert_eq!(file_name("WsTicket"), "ws-ticket.schema.json");
    assert_eq!(file_name("HTTPStatus"), "http-status.schema.json");
    assert_eq!(file_name("V1Battery"), "v1-battery.schema.json");
}
