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
//!   fields (`mesh_id`, `carrier`, `channel`, `raw_channel`, `share_pct`, `bat_iface`, `interface_override`)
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
use serde::Serialize;
use serde_json::{json, Map, Value};

use ados_groundlink::gs_config::MeshConfig;
use ados_supervisor::config::VALID_ROLES;
use ados_supervisor::role::{role_units, ALL_ROLE_UNITS};

use ados_control_core::state::AppState;

use super::wire::Reply;

// ---------------------------------------------------------------------------
// Mesh-role gating (the profile gate runs on the route layer).
// ---------------------------------------------------------------------------

/// The not-in-mesh error: a 404 whose `detail` is the nested
/// `{"error": {"code": "E_NOT_IN_MESH"}}` object the mesh reads raise on a `direct`
/// node.
fn not_in_mesh() -> Response {
    ados_control_core::routes::error::nested(
        StatusCode::NOT_FOUND,
        json!({"code": "E_NOT_IN_MESH"}),
    )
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

/// `GET /mesh/config`: the configured mesh transport fields, or `configError`
/// alone when the config cannot be loaded (never the defaults). A transport
/// field is absent only beside `configError`; `interface_override` and
/// `mesh_id` are `null` when unset.
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct MeshConfigRead {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bat_iface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carrier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
    #[serde(rename = "configError", skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_override: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mesh_id: Option<Option<String>>,
    /// 5 GHz channel of the `raw` carrier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_channel: Option<u8>,
    /// Percent of each cycle the `raw` carrier transmits on a shared adapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_pct: Option<u8>,
}

/// The mesh-config route body: the transport fields, or `configError` alone
/// when the config cannot be loaded (never the defaults).
fn mesh_config_body(mesh: Result<MeshConfig, String>) -> MeshConfigRead {
    match mesh {
        Ok(mesh) => MeshConfigRead {
            bat_iface: Some(mesh.bat_iface),
            carrier: Some(mesh.carrier),
            channel: Some(mesh.channel),
            config_error: None,
            interface_override: Some(mesh.interface_override),
            mesh_id: Some(mesh.mesh_id),
            raw_channel: Some(mesh.raw_channel),
            share_pct: Some(mesh.share_pct),
        },
        Err(config_error) => MeshConfigRead {
            config_error: Some(config_error),
            ..MeshConfigRead::default()
        },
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
        &mesh_state_path(&state.paths.run_dir),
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
    ados_control_core::sidecar::read_versioned(path, "mesh-state").unwrap_or_default()
}

/// `GET /mesh/neighbors`: the snapshot's neighbour list. The entries are the
/// mesh poll loop's own records, passed through.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MeshNeighbors {
    pub neighbors: Value,
}

/// `GET /mesh/routes`: the routes, aliased to the neighbour list.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MeshRoutes {
    pub routes: Value,
}

/// `GET /mesh/gateways`: the gateway list and the selected gateway (`null`
/// when none is selected), passed through from the snapshot.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MeshGateways {
    pub gateways: Value,
    pub selected: Value,
}

/// Project the `/mesh/neighbors` shape from a snapshot body: `{"neighbors": ...}`,
/// defaulting to the empty list.
fn slice_neighbors(detail: &Map<String, Value>) -> MeshNeighbors {
    MeshNeighbors {
        neighbors: detail
            .get("neighbors")
            .cloned()
            .unwrap_or_else(|| json!([])),
    }
}

/// Project the `/mesh/routes` shape: `{"routes": <neighbors>}`. Routes are aliased to
/// neighbors on the live path today.
fn slice_routes(detail: &Map<String, Value>) -> MeshRoutes {
    MeshRoutes {
        routes: detail
            .get("neighbors")
            .cloned()
            .unwrap_or_else(|| json!([])),
    }
}

/// Project the `/mesh/gateways` shape: `{"gateways": ..., "selected": ...}`. The store
/// path keys `selected` off `selected_gateway`.
fn slice_gateways(detail: &Map<String, Value>) -> MeshGateways {
    MeshGateways {
        gateways: detail.get("gateways").cloned().unwrap_or_else(|| json!([])),
        selected: detail
            .get("selected_gateway")
            .cloned()
            .unwrap_or(Value::Null),
    }
}

/// `GET /role`: the sentinel's role, the configured role (or the config load
/// fault in its place), the supported roles, the units the current role owns
/// and every role-owned unit.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MeshRoleRead {
    pub all_mesh_units: &'static [&'static str],
    #[serde(rename = "configError", skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured: Option<String>,
    pub role: String,
    pub supported: &'static [&'static str],
    pub units: &'static [&'static str],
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
pub async fn get_role(State(state): State<AppState>) -> Json<MeshRoleRead> {
    let configured = configured_role_at(&state.paths.config);
    let current = ados_config::read_mesh_role(&ados_config::mesh_role_path());
    Json(role_body(&current, &configured))
}

/// The role read's body for the sentinel's `current` role and the config's
/// `configured` one (or the config load error).
fn role_body(current: &str, configured: &Result<String, String>) -> MeshRoleRead {
    let (configured, config_error) = match configured {
        Ok(role) => (Some(role.clone()), None),
        Err(e) => (None, Some(e.clone())),
    };
    MeshRoleRead {
        all_mesh_units: &ALL_ROLE_UNITS,
        config_error,
        configured,
        role: current.to_owned(),
        supported: &VALID_ROLES,
        units: role_units(current),
    }
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh` → the batman-adv state snapshot.
///
/// 404 with `E_PROFILE_MISMATCH` off a ground station, 404 with `E_NOT_IN_MESH` on a
/// `direct` node. Otherwise the store's most-recent `mesh.state` body, falling back to
/// the `mesh-state.json` sidecar (the empty object when neither is available).
pub async fn get_mesh_health(State(state): State<AppState>) -> Reply<Map<String, Value>> {
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return Err(not_in_mesh());
    }
    Ok(Json(current_mesh_snapshot(&state).await))
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/neighbors
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/neighbors` → the `{neighbors}` slice. Same gates as
/// `/mesh`.
pub async fn get_mesh_neighbors(State(state): State<AppState>) -> Reply<MeshNeighbors> {
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return Err(not_in_mesh());
    }
    Ok(Json(slice_neighbors(&current_mesh_snapshot(&state).await)))
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/routes
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/routes` → the `{routes}` slice (aliased to
/// neighbors). Same gates as `/mesh`.
pub async fn get_mesh_routes(State(state): State<AppState>) -> Reply<MeshRoutes> {
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return Err(not_in_mesh());
    }
    Ok(Json(slice_routes(&current_mesh_snapshot(&state).await)))
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/gateways
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/gateways` → the `{gateways, selected}` slice. Same
/// gates as `/mesh`.
pub async fn get_mesh_gateways(State(state): State<AppState>) -> Reply<MeshGateways> {
    if ados_config::read_mesh_role(&ados_config::mesh_role_path()) == "direct" {
        return Err(not_in_mesh());
    }
    Ok(Json(slice_gateways(&current_mesh_snapshot(&state).await)))
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/mesh/config
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/mesh/config` → the configured mesh transport fields. 404
/// with `E_PROFILE_MISMATCH` off a ground station, otherwise always 200 with `{mesh_id,
/// carrier, channel, bat_iface, interface_override}` off the effective agent config, or
/// `{configError}` when the config is malformed.
pub async fn get_mesh_config(State(state): State<AppState>) -> Json<MeshConfigRead> {
    Json(mesh_config_body(mesh_config_at(&state.paths.config)))
}

#[cfg(test)]
mod tests;
