//! The agent's native route table (`schemas/api/routes.json`, written by the
//! `ados-control` schema test) as client constants: `AGENT_ROUTES` in
//! TypeScript, with each route's request and response validators, and
//! `AgentRoutes` in Kotlin.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// `schemas/api/routes.json`.
#[derive(Debug, Deserialize)]
pub(crate) struct RouteTable {
    /// Type name → schema file name in `schemas/api/`.
    pub schemas: BTreeMap<String, String>,
    pub routes: Vec<RouteRow>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RouteRow {
    /// `GET`, `POST`, ..., or `WS` for a WebSocket upgrade.
    pub method: String,
    pub path: String,
    pub request: Option<String>,
    pub response: Option<String>,
}

pub(crate) fn read(agent_repo: &Path) -> RouteTable {
    let path = agent_repo.join("schemas/api/routes.json");
    let raw =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let table: RouteTable =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
    for r in &table.routes {
        for name in r.request.iter().chain(r.response.iter()) {
            assert!(
                table.schemas.contains_key(name),
                "routes.json names {name} for {} {} but lists no schema file for it",
                r.method,
                r.path
            );
        }
    }
    table
}

fn pascal(word: &str) -> String {
    word.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            let first = c.next().map(|f| f.to_ascii_uppercase());
            first.into_iter().chain(c).collect::<String>()
        })
        .collect()
}

/// The constant name of a route: the lower-case method then each path segment
/// after `/api` in PascalCase, a `{param}` segment as `By<Param>`.
/// `GET /api/v1/battery` → `getV1Battery`,
/// `POST /api/services/{name}/restart` → `postServicesByNameRestart`.
pub(crate) fn route_key(method: &str, path: &str) -> String {
    let mut key = method.to_ascii_lowercase();
    let segments = path.trim_start_matches('/').split('/');
    let segments = segments.skip_while(|s| *s == "api");
    for seg in segments {
        if let Some(param) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            key.push_str("By");
            key.push_str(&pascal(param.trim_start_matches('*')));
        } else {
            key.push_str(&pascal(seg));
        }
    }
    key
}

/// Every route with its key, in table order; panics on a key collision.
fn keyed(table: &RouteTable) -> Vec<(String, &RouteRow)> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    table
        .routes
        .iter()
        .map(|r| {
            let key = route_key(&r.method, &r.path);
            if let Some(prev) = seen.insert(key.clone(), format!("{} {}", r.method, r.path)) {
                panic!(
                    "route key {key} is shared by {prev} and {} {}",
                    r.method, r.path
                );
            }
            (key, r)
        })
        .collect()
}

/// `AGENT_ROUTES` and the path helper, after the validators it references.
pub(crate) fn emit_ts(table: &RouteTable) -> String {
    let schema = |name: &Option<String>| match name {
        Some(n) => format!("{n}Schema"),
        None => "null".to_string(),
    };
    let mut out = String::from(
        "\n/** One native agent route. `request` and `response` validate the JSON\n \
         * bodies the handler declares; `null` where the body is an open JSON\n \
         * value or there is none. `WS` marks a WebSocket upgrade. */\n\
         export interface AgentRoute {\n  readonly method: \"GET\" | \"POST\" | \"PUT\" | \"DELETE\" | \"PATCH\" | \"WS\";\n  \
         readonly path: string;\n  readonly request: z.ZodType<unknown> | null;\n  \
         readonly response: z.ZodType<unknown> | null;\n}\n\n\
         /** Every route the agent's native front serves. */\n\
         export const AGENT_ROUTES = {\n",
    );
    for (key, r) in keyed(table) {
        out.push_str(&format!(
            "  {key}: {{ method: \"{}\", path: \"{}\", request: {}, response: {} }},\n",
            r.method,
            r.path,
            schema(&r.request),
            schema(&r.response)
        ));
    }
    out.push_str(
        "} as const satisfies Record<string, AgentRoute>;\n\n\
         export type AgentRouteName = keyof typeof AGENT_ROUTES;\n\n\
         /** A route template with its `{param}` segments filled. A `{*tail}`\n \
         * segment keeps its slashes; every other value is URI-encoded. */\n\
         export function agentPath(\n  template: string,\n  params: Readonly<Record<string, string | number>> = {},\n): string {\n  \
         return template.replace(/\\{(\\*?)(\\w+)\\}/g, (_, tail: string, name: string) => {\n    \
         const value = params[name];\n    \
         if (value === undefined) throw new Error(`missing path parameter ${name} for ${template}`);\n    \
         return tail ? String(value) : encodeURIComponent(String(value));\n  });\n}\n",
    );
    out
}

/// `AgentRoutes`: every route as an `AgentRoute(method, path)` constant.
pub(crate) fn emit_kotlin(table: &RouteTable) -> String {
    let mut out = String::from(
        "\n/** One native agent route; `method` is `WS` for a WebSocket upgrade. */\n\
         data class AgentRoute(val method: String, val path: String) {\n    \
         /** [path] with its `{param}` segments filled from [params]. */\n    \
         fun fill(vararg params: Pair<String, String>): String =\n        \
         params.fold(path) { acc, (name, value) -> acc.replace(\"{$name}\", value).replace(\"{*$name}\", value) }\n}\n\n\
         /** Every route the agent's native front serves. */\n\
         object AgentRoutes {\n",
    );
    for (key, r) in keyed(table) {
        let path = r.path.replace('$', "\\$");
        out.push_str(&format!(
            "    val {key} = AgentRoute(\"{}\", \"{path}\")\n",
            r.method
        ));
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_keys_name_method_and_segments() {
        assert_eq!(route_key("GET", "/api/v1/battery"), "getV1Battery");
        assert_eq!(
            route_key("POST", "/api/services/{name}/restart"),
            "postServicesByNameRestart"
        );
        assert_eq!(route_key("POST", "/api/_ws/ticket"), "postWsTicket");
        assert_eq!(route_key("GET", "/healthz"), "getHealthz");
        assert_eq!(route_key("WS", "/api/v1/nav/stream"), "wsV1NavStream");
        assert_eq!(
            route_key("GET", "/api/v1/ground-station/tiles/{*rest}"),
            "getV1GroundStationTilesByRest"
        );
    }

    #[test]
    #[should_panic(expected = "route key getAB is shared")]
    fn a_key_collision_panics() {
        let table = RouteTable {
            schemas: BTreeMap::new(),
            routes: vec![
                RouteRow {
                    method: "GET".into(),
                    path: "/api/a-b".into(),
                    request: None,
                    response: None,
                },
                RouteRow {
                    method: "GET".into(),
                    path: "/api/a_b".into(),
                    request: None,
                    response: None,
                },
            ],
        };
        emit_ts(&table);
    }
}
