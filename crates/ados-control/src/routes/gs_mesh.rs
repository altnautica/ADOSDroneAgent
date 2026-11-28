//! Ground-station mesh role + state read routes.
//!
//! Six read-only routes the GCS Hardware tab polls on a ground-station node. All
//! are profile-gated: a node whose resolved profile is not `ground-station` gets
//! a 404 with the `E_PROFILE_MISMATCH` code. The mesh-state reads add a second
//! gate: a node in the `direct` role is not in a mesh, so they 404 with
//! `E_NOT_IN_MESH`.
//!
//! - **`GET /api/v1/ground-station/role`** — the current mesh role (read from the
//!   on-disk role sentinel, defaulting to `direct`), the role configured in the
//!   agent config, the supported-role list, the systemd units the current role
//!   owns, and every role-owned unit (the supervisor's role table, the one the
//!   transition drives). Always 200 on a ground station.
//! - **`GET /api/v1/ground-station/mesh`** — a snapshot of batman-adv state. 404
//!   with `E_NOT_IN_MESH` on a `direct` node. Reads the durable store's most-recent
//!   `mesh.state` event first (the relay/receiver poll loop ships the same body it
//!   writes to the sidecar), falling back to the `/run/ados/mesh-state.json`
//!   sidecar when the store has nothing current. Both reads are age-gated to the
//!   `/status` snapshot window, so a dead poll loop reads as the empty object
//!   rather than as its last mesh; never a 500.
//! - **`GET /api/v1/ground-station/mesh/neighbors`** — the `{neighbors}` slice of
//!   that snapshot.
//! - **`GET /api/v1/ground-station/mesh/routes`** — the `{routes}` slice (routes
//!   are aliased to neighbors on the live path today).
//! - **`GET /api/v1/ground-station/mesh/gateways`** — the `{gateways, selected}`
//!   slice.
//! - **`GET /api/v1/ground-station/mesh/config`** — the configured mesh transport
//!   fields (`mesh_id`, `carrier`, `channel`, `bat_iface`, `interface_override`)
//!   off the agent config, with the same defaults the config model carries when
//!   the section is absent. Always 200 on a ground station.
//!
//! The websocket routes (`/ws/uplink`, `/ws/mesh`) and the write routes
//! (`PUT /role`, `PUT /mesh/gateway_preference`, `PUT /mesh/config`) stay on the
//! residual surface; only the exact-path GET reads move here.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use ados_groundlink::gs_config::MeshConfig;
use ados_supervisor::config::VALID_ROLES;
use ados_supervisor::role::{role_units, ALL_ROLE_UNITS};

use crate::state::AppState;

// ---------------------------------------------------------------------------
// Profile + role gating (ground-station profile, then the mesh role sentinel).
// ---------------------------------------------------------------------------

/// Resolve the wire profile off explicit config + profile.conf + role-sentinel
/// paths. The native surface resolves the profile the same way the heartbeat does
/// (`crate::profile`), so a node installed with `profile: auto` that resolves to
/// `ground-station` passes the gate even though its raw config field is `"auto"`.
/// Threaded so a test drives the gate against a tempdir without mutating the
/// process environment.
fn resolved_profile_at(config: &Path, profile_conf: &Path, role_path: &Path) -> String {
    let config_profile = config_agent_profile_at(config);
    let (profile, _role) =
        crate::profile::current_profile_and_role_at(&config_profile, profile_conf, role_path);
    profile
}

/// True when the node's resolved profile is a ground station.
fn is_ground_station() -> bool {
    is_ground_station_at(
        &config_path(),
        &ados_config::profile_conf_path(),
        &ados_config::mesh_role_path(),
    )
}

/// The path-injectable core of [`is_ground_station`], for tests.
fn is_ground_station_at(config: &Path, profile_conf: &Path, role_path: &Path) -> bool {
    resolved_profile_at(config, profile_conf, role_path) == "ground-station"
}

/// The profile-mismatch error: a 404 whose `detail` is the nested
/// `{"error": {"code": "E_PROFILE_MISMATCH"}}` object the gate raises (NOT a plain
/// string). Built directly here because the shared `crate::routes::detail` helper
/// emits a string `detail`, which would not match this route's nested shape.
fn profile_mismatch() -> Response {
    nested_detail(StatusCode::NOT_FOUND, json!({"code": "E_PROFILE_MISMATCH"}))
}

/// The not-in-mesh error: a 404 whose `detail` is the nested
/// `{"error": {"code": "E_NOT_IN_MESH"}}` object the mesh reads raise on a `direct`
/// node.
fn not_in_mesh() -> Response {
    nested_detail(StatusCode::NOT_FOUND, json!({"code": "E_NOT_IN_MESH"}))
}

/// Build a `(status, {"detail": {"error": <error>}})` response. FastAPI wraps an
/// `HTTPException(detail={"error": {...}})` as `{"detail": {"error": {...}}}`, so
/// the native body matches byte-for-byte.
fn nested_detail(status: StatusCode, error: Value) -> Response {
    use axum::response::IntoResponse;
    (status, Json(json!({ "detail": { "error": error } }))).into_response()
}

// ---------------------------------------------------------------------------
// Config seam: the agent config the role + mesh-config routes read.
// ---------------------------------------------------------------------------

/// The config path (`ADOS_CONFIG`, default `/etc/ados/config.yaml`), the same seam
/// the wave-1 status/wfb routes resolve under.
fn config_path() -> PathBuf {
    let raw =
        std::env::var("ADOS_CONFIG").unwrap_or_else(|_| crate::config::CONFIG_YAML.to_string());
    PathBuf::from(raw)
}

/// The raw `agent.profile` value from an explicit config path, defaulting to
/// `"auto"` when the section/field is absent — the same default the Python
/// `AgentConfig.profile` carries, so the profile resolver sees the identical input.
/// Threaded so a test drives it against a tempdir without touching the environment.
fn config_agent_profile_at(config: &Path) -> String {
    #[derive(Debug, Clone, Deserialize)]
    struct AgentSection {
        #[serde(default = "default_profile")]
        profile: String,
    }
    fn default_profile() -> String {
        "auto".to_string()
    }
    #[derive(Debug, Clone, Default, Deserialize)]
    struct ProfileConfig {
        #[serde(default)]
        agent: Option<AgentSection>,
    }
    let cfg: ProfileConfig = std::fs::read_to_string(config)
        .ok()
        .and_then(|text| serde_norway::from_str(&text).ok())
        .unwrap_or_default();
    cfg.agent.map(|a| a.profile).unwrap_or_else(default_profile)
}

/// JSON pointer of the configured mesh role.
const ROLE_POINTER: &str = "/ground_station/role";
/// JSON pointer of the mesh transport slice.
const MESH_POINTER: &str = "/ground_station/mesh";

/// The configured `ground_station.role` (schema default `direct`), or the load
/// error when `config.yaml` is malformed.
fn configured_role_at(config: &Path) -> Result<String, String> {
    ados_config::schema::load_slice(config, ROLE_POINTER)
}

/// The `ground_station.mesh` slice in the type the mesh service runs on, or the
/// load error when `config.yaml` is malformed.
fn mesh_config_at(config: &Path) -> Result<MeshConfig, String> {
    ados_config::schema::load_slice(config, MESH_POINTER)
}

/// The mesh-config route body: the transport fields, or `configError` alone
/// when the config cannot be loaded (never the defaults).
fn mesh_config_body(mesh: Result<MeshConfig, String>) -> Value {
    match mesh {
        Ok(mesh) => json!({
            "mesh_id": mesh.mesh_id,
            "carrier": mesh.carrier,
            "channel": mesh.channel,
            "bat_iface": mesh.bat_iface,
            "interface_override": mesh.interface_override,
        }),
        Err(e) => json!({ "configError": e }),
    }
}

// ---------------------------------------------------------------------------
// Mesh-state seam: the sidecar file + the durable store's `mesh.state` event.
// ---------------------------------------------------------------------------

/// The live mesh-state sidecar (`<run dir>/mesh-state.json`), written by the
/// native mesh poll loop.
fn mesh_state_path(run_dir: &Path) -> PathBuf {
    run_dir.join(ados_protocol::paths::MESH_STATE_JSON)
}

/// How fresh a mesh snapshot must be to be served as the current mesh: the same
/// window the `/status` mesh block applies to the same `mesh.state` rows and
/// sidecar, so the two surfaces never disagree about a dead poll loop.
fn mesh_fresh_window() -> std::time::Duration {
    std::time::Duration::from_secs_f64(crate::routes::gs_status::SNAPSHOT_FRESH_S)
}

/// The current mesh-state body: the store's newest `mesh.state` event the
/// relay/receiver poll loop shipped (the same body written to `mesh-state.json`),
/// else the sidecar itself, each only when written inside [`mesh_fresh_window`].
/// The empty object when neither is current: the poll loop writes at ~1 Hz, so an
/// older snapshot is the last thing a dead loop wrote, not the mesh.
async fn current_mesh_snapshot(state: &AppState) -> Map<String, Value> {
    if let Some(detail) = state
        .logd
        .fresh_event_detail("mesh.state", mesh_fresh_window())
        .await
    {
        return detail;
    }
    fresh_mesh_sidecar(
        &mesh_state_path(&state.run_dir),
        std::time::SystemTime::now(),
    )
}

/// The mesh-state sidecar when its mtime is inside [`mesh_fresh_window`] of
/// `now`, else the empty object.
fn fresh_mesh_sidecar(path: &Path, now: std::time::SystemTime) -> Map<String, Value> {
    // Absent, aged out, or future-dated (an unprovable age) all read as no mesh.
    if !ados_protocol::sidecar::file_age(path, now).is_some_and(|age| age <= mesh_fresh_window()) {
        return Map::new();
    }
    crate::sidecar::read_versioned(path, "mesh-state").unwrap_or_default()
}

/// Project the `/mesh/neighbors` shape from a snapshot body: `{"neighbors": ...}`,
/// defaulting to the empty list.
fn slice_neighbors(detail: &Map<String, Value>) -> Value {
    json!({ "neighbors": detail.get("neighbors").cloned().unwrap_or_else(|| json!([])) })
}

/// Project the `/mesh/routes` shape: `{"routes": <neighbors>}`. Routes are aliased to
/// neighbors on the live path today.
fn slice_routes(detail: &Map<String, Value>) -> Value {
    json!({ "routes": detail.get("neighbors").cloned().unwrap_or_else(|| json!([])) })
}

/// Project the `/mesh/gateways` shape: `{"gateways": ..., "selected": ...}`. The store
/// path keys `selected` off `selected_gateway`.
fn slice_gateways(detail: &Map<String, Value>) -> Value {
    json!({
        "gateways": detail.get("gateways").cloned().unwrap_or_else(|| json!([])),
        "selected": detail.get("selected_gateway").cloned().unwrap_or(Value::Null),
    })
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/role
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/role` → the current mesh role + capability hint.
///
/// 404 with `E_PROFILE_MISMATCH` off a ground station. Otherwise always 200 with
/// `{role, configured, supported, units, all_mesh_units}`: `role` from the on-disk
/// sentinel, `configured` from the agent config (default `direct`), the supported list,
/// the units the current role owns, and every role-owned unit. A malformed config
/// replaces `configured` with `configError`.
pub async fn get_role() -> Response {
    use axum::response::IntoResponse;
    if !is_ground_station() {
        return profile_mismatch();
    }
    let configured = configured_role_at(&config_path());
    let current = ados_config::read_mesh_role(&ados_config::mesh_role_path());
    Json(role_body(&current, &configured)).into_response()
}

/// The role read's body for the sentinel's `current` role and the config's
/// `configured` one (or the config load error).
fn role_body(current: &str, configured: &Result<String, String>) -> Value {
    let mut body = json!({
        "role": current,
        "supported": VALID_ROLES,
        "units": role_units(current),
        "all_mesh_units": ALL_ROLE_UNITS,
    });
    match configured {
        Ok(role) => body["configured"] = json!(role),
        Err(e) => body["configError"] = json!(e),
    }
    body
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh` → the batman-adv state snapshot.
///
/// 404 with `E_PROFILE_MISMATCH` off a ground station, 404 with `E_NOT_IN_MESH` on a
/// `direct` node. Otherwise the store's most-recent `mesh.state` body, falling back to
/// the `mesh-state.json` sidecar (the empty object when neither is available).
pub async fn get_mesh_health(State(state): State<AppState>) -> Response {
    use axum::response::IntoResponse;
    if !is_ground_station() {
        return profile_mismatch();
    }
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return not_in_mesh();
    }
    Json(Value::Object(current_mesh_snapshot(&state).await)).into_response()
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/neighbors
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/neighbors` → the `{neighbors}` slice. Same gates as
/// `/mesh`.
pub async fn get_mesh_neighbors(State(state): State<AppState>) -> Response {
    use axum::response::IntoResponse;
    if !is_ground_station() {
        return profile_mismatch();
    }
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return not_in_mesh();
    }
    Json(slice_neighbors(&current_mesh_snapshot(&state).await)).into_response()
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/routes
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/routes` → the `{routes}` slice (aliased to
/// neighbors). Same gates as `/mesh`.
pub async fn get_mesh_routes(State(state): State<AppState>) -> Response {
    use axum::response::IntoResponse;
    if !is_ground_station() {
        return profile_mismatch();
    }
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return not_in_mesh();
    }
    Json(slice_routes(&current_mesh_snapshot(&state).await)).into_response()
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/gateways
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/gateways` → the `{gateways, selected}` slice. Same
/// gates as `/mesh`.
pub async fn get_mesh_gateways(State(state): State<AppState>) -> Response {
    use axum::response::IntoResponse;
    if !is_ground_station() {
        return profile_mismatch();
    }
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return not_in_mesh();
    }
    Json(slice_gateways(&current_mesh_snapshot(&state).await)).into_response()
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/config
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/config` → the configured mesh transport fields. 404
/// with `E_PROFILE_MISMATCH` off a ground station, otherwise always 200 with `{mesh_id,
/// carrier, channel, bat_iface, interface_override}` off the effective agent config, or
/// `{configError}` when the config is malformed.
pub async fn get_mesh_config() -> Response {
    use axum::response::IntoResponse;
    if !is_ground_station() {
        return profile_mismatch();
    }
    Json(mesh_config_body(mesh_config_at(&config_path()))).into_response()
}

#[cfg(test)]
mod tests;
