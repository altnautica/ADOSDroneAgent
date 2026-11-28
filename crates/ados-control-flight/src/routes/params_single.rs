//! Single flight-controller parameter read route.
//!
//! `GET /api/params/{name}` returns one cached FC parameter by name. It reads the
//! same source the full parameter list ([`crate::routes::params`]) reads — the
//! MAVLink router's on-disk parameter cache ([`crate::param_store`]) — and filters
//! it to the one requested name. The map used to ride the vehicle-state IPC
//! snapshot as a `params` blob; it left that snapshot because republishing ~24 KB
//! of parameters ten times a second is what made a relayed read need ~21 aux-lane
//! fragments. The native front sits in front of the standalone API process, which
//! holds no in-process parameter cache or vehicle-state object, so the file the
//! router persists atomically is the only production-reachable source.
//!
//! When the name is present the body is `{"name": <name>, "value": <value>}` with
//! the value passed through verbatim from the cache (preserving its exact JSON
//! number form, the same way the full-list route clones the blob). When the name
//! is absent — an empty cache, or a name not in it — the route returns
//! 404 `{"detail": "Parameter '<name>' not found"}`. A cache that exists but cannot be
//! read or parsed is a 503.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use ados_control_core::routes::error::ApiError;
use ados_control_core::state::AppState;

/// One cached FC parameter, fields in sorted-key order.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ParamValue {
    pub name: String,
    /// The value in the JSON number form the router cached it in.
    #[schemars(with = "f64")]
    pub value: Value,
}

/// `GET /api/params/{name}` → `{"name", "value"}` for a cached FC parameter, or a
/// 404 `{"detail"}` when the name is not in the cache.
///
/// Reads the value from the router's on-disk parameter cache (the same source the
/// full-list read uses). A name present in the cache returns `200` with the value
/// verbatim; an absent file or a missing name returns `404` with the not-found
/// message. A cache file that exists but cannot be read
/// or parsed is a `503`, never a false "not found".
pub async fn get_param(
    Path(name): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<ParamValue>, ApiError> {
    let mut params = ados_control_core::param_store::read_param_blob(&state.params_path)
        .map_err(|e| ApiError::detail(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
    match params.remove(&name) {
        Some(value) => Ok(Json(ParamValue { name, value })),
        None => Err(ApiError::detail(
            StatusCode::NOT_FOUND,
            format!("Parameter '{name}' not found"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_control_core::auth::PairingState;
    use ados_control_core::ipc::{LogdQueryClient, MavlinkIpcClient, StateIpcClient};
    use ados_control_core::state::PairingPaths;
    use axum::response::{IntoResponse, Response};
    use serde_json::json;
    use std::sync::Arc;

    /// The route as the HTTP response it answers.
    async fn get_param(name: Path<String>, state: State<AppState>) -> Response {
        super::get_param(name, state).await.into_response()
    }

    /// The typed body serializes byte for byte as the `json!` body the route
    /// built before, integer and float forms kept.
    #[test]
    fn the_typed_body_matches_the_untyped_body() {
        for value in [json!(500.0), json!(1), json!(0.135)] {
            let typed = ParamValue {
                name: "WPNAV_SPEED".into(),
                value: value.clone(),
            };
            assert_eq!(
                serde_json::to_string(&typed).unwrap(),
                json!({ "name": "WPNAV_SPEED", "value": value }).to_string()
            );
        }
    }

    /// Build an `AppState` for a handler test: the parameter cache pointed inside
    /// `dir`, a disconnected state client, and inert paths/clients for the rest.
    /// The read path only touches the cache file, so the state/MAVLink/logd clients
    /// point at absent sockets and are never exercised.
    fn test_state(dir: &std::path::Path) -> AppState {
        let pairing = Arc::new(PairingState::with_path(dir.join("pairing.json")));
        let state = StateIpcClient::disconnected();
        let mavlink = MavlinkIpcClient::new(dir.join("absent-mavlink.sock"));
        let logd = LogdQueryClient::new(dir.join("absent-logd.sock"));
        let pairing_paths = PairingPaths {
            config: dir.join("config.yaml"),
            pairing_json: dir.join("pairing.json"),
            wfb_key_dir: dir.join("wfb"),
            bind_state: dir.join("bind-state.json"),
            profile_conf: dir.join("profile.conf"),
            mesh_role: dir.join("mesh-role"),
            relay_secret: dir.join("relay-peer-secret"),
        };
        AppState::new(
            pairing,
            state,
            mavlink,
            logd,
            dir.join("board.json"),
            pairing_paths,
            std::sync::Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
                dir.join("dashboard-pin.json"),
            )),
            std::sync::Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
                dir.join("mcp-token.json"),
            )),
        )
        .with_params_path(dir.join("params.json"))
    }

    /// Write a router-shaped parameter cache at the path `test_state` reads. The
    /// values are `Value` rather than `f64` so a test can pin the integer form.
    fn write_cache(dir: &std::path::Path, entries: &[(&str, Value)]) {
        let doc: serde_json::Map<String, Value> = entries
            .iter()
            .map(|(name, value)| {
                (
                    (*name).to_string(),
                    json!({ "value": value, "param_type": 9, "last_updated": 1.0 }),
                )
            })
            .collect();
        std::fs::write(
            dir.join("params.json"),
            serde_json::to_vec(&Value::Object(doc)).unwrap(),
        )
        .unwrap();
    }

    /// Read a response body as JSON.
    async fn body_json(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn present_param_is_a_200_with_the_name_and_value() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        write_cache(
            dir.path(),
            &[
                ("WPNAV_SPEED", json!(500.0)),
                ("ATC_RAT_RLL_P", json!(0.135)),
            ],
        );
        let resp = get_param(Path("WPNAV_SPEED".to_string()), State(state)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(
            body,
            json!({ "name": "WPNAV_SPEED", "value": 500.0 }),
            "the 200 body is exactly {{name, value}}"
        );
    }

    #[tokio::test]
    async fn an_integer_valued_param_keeps_its_integer_json_form() {
        // Not coerced to a float, matching the full-list route which clones the
        // cached value verbatim.
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        write_cache(dir.path(), &[("SYSID_THISMAV", json!(1))]);
        let resp = get_param(Path("SYSID_THISMAV".to_string()), State(state)).await;
        let body = body_json(resp).await;
        assert_eq!(body["value"], json!(1));
        assert!(
            body["value"].is_i64() || body["value"].is_u64(),
            "integer form preserved"
        );
    }

    #[tokio::test]
    async fn absent_param_is_a_404_with_the_fastapi_message() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        write_cache(dir.path(), &[("WPNAV_SPEED", json!(500.0))]);
        let resp = get_param(Path("NO_SUCH_PARAM".to_string()), State(state)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_json(resp).await;
        assert_eq!(
            body,
            json!({ "detail": "Parameter 'NO_SUCH_PARAM' not found" }),
            "the 404 body carries the byte-exact FastAPI not-found detail"
        );
    }

    #[tokio::test]
    async fn an_absent_cache_file_is_the_404_not_found_case_never_a_500() {
        // No cache file at all (a fresh boot, or no router running) reads as
        // not-found: a 404.
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let resp = get_param(Path("WPNAV_SPEED".to_string()), State(state)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_json(resp).await;
        assert_eq!(
            body,
            json!({ "detail": "Parameter 'WPNAV_SPEED' not found" })
        );
    }

    #[tokio::test]
    async fn a_params_blob_left_on_the_snapshot_is_not_read() {
        // The producer no longer publishes one; serving a stale blob as a fallback
        // would answer from a map nothing writes any more.
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        state.state.set_snapshot_for_test(json!({
            "fc_connected": true,
            "params": { "GHOST": 1.0 },
        }));
        let resp = get_param(Path("GHOST".to_string()), State(state)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
