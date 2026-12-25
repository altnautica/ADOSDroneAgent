//! `/api/v1/peripherals/*`: the registered peripherals, their live state, and
//! the actions this agent can run on them.
//!
//! A manifest may declare an action nothing here implements: it is left out of
//! the listing, so no surface offers a button that cannot work, and invoking it
//! is a `501`. Configuration is refused the same way, because no process reads
//! one.

use std::sync::Arc;
use std::time::Duration;

use ados_control_core::probe::{offload, on_path};
use ados_control_core::routes::error::ApiError;
use ados_control_core::state::AppState;
use ados_control_core::vehicle_guard::node_profile;
use ados_proc::run::{run, RunOutcome};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::manifest::PeripheralManifest;
use super::registry::{self, Registry};

/// The one action implemented here: restarting the radio of its peripheral.
const RADIO_PERIPHERAL: &str = "ados.rtl8812eu-radio";
const RESTART_RADIO: &str = "restart_radio";

fn dispatchable(peripheral: &str, action: &str) -> bool {
    (peripheral, action) == (RADIO_PERIPHERAL, RESTART_RADIO)
}

/// A registered peripheral and its live state.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PeripheralEntry {
    #[serde(flatten)]
    pub manifest: PeripheralManifest,
    pub connected: bool,
    /// Unix seconds; null when it was never seen.
    pub last_seen: Option<f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PeripheralList {
    pub peripherals: Vec<PeripheralEntry>,
    pub count: usize,
}

fn entry(registry: &Registry, manifest: &PeripheralManifest) -> PeripheralEntry {
    let (connected, last_seen) = registry.state(manifest);
    let mut manifest = manifest.clone();
    let id = &manifest.id;
    manifest.actions.retain(|a| dispatchable(id, &a.id));
    if manifest.status_endpoint.as_deref().unwrap_or("").is_empty() {
        manifest.status_endpoint = Some(format!("/api/v1/peripherals/{}", manifest.id));
    }
    PeripheralEntry {
        manifest,
        connected,
        last_seen,
    }
}

async fn registry_of(state: &AppState) -> Option<Arc<Registry>> {
    let paths = Arc::clone(&state.paths);
    offload(move || registry::for_etc_dir(&paths.etc_dir)).await
}

/// An object `detail`, the shape these routes' clients read.
fn refused(status: StatusCode, body: Value) -> Response {
    (status, Json(json!({ "detail": body }))).into_response()
}

fn not_found(id: &str) -> Response {
    refused(
        StatusCode::NOT_FOUND,
        json!({ "code": "E_PERIPHERAL_NOT_FOUND", "peripheral_id": id }),
    )
}

fn failed(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    refused(status, json!({ "code": code, "message": message.into() }))
}

/// `GET /api/v1/peripherals`.
pub async fn list(State(state): State<AppState>) -> Json<PeripheralList> {
    let registry = registry_of(&state).await;
    let peripherals = offload(move || {
        registry.map_or_else(Vec::new, |r| {
            r.manifests().iter().map(|m| entry(&r, m)).collect()
        })
    })
    .await
    .unwrap_or_default();
    Json(PeripheralList {
        count: peripherals.len(),
        peripherals,
    })
}

/// `GET /api/v1/peripherals/{peripheral_id}`.
#[allow(clippy::result_large_err)]
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<PeripheralEntry>, Response> {
    let registry = registry_of(&state).await;
    let wanted = id.clone();
    let found = offload(move || {
        let registry = registry?;
        registry.get(&wanted).map(|m| entry(&registry, m))
    })
    .await
    .flatten();
    found.map(Json).ok_or_else(|| not_found(&id))
}

/// `POST /api/v1/peripherals/{peripheral_id}/config`: refused, because no
/// process on this node reads a peripheral's configuration.
pub async fn configure(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(_): Json<Map<String, Value>>,
) -> Response {
    if registry_of(&state)
        .await
        .is_none_or(|r| r.get(&id).is_none())
    {
        return not_found(&id);
    }
    ApiError::coded(StatusCode::NOT_IMPLEMENTED, "E_NOT_SUPPORTED")
        .message("peripheral configuration is not supported on this agent")
        .with("peripheral_id", id)
        .into_response()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PeripheralActionRequest {
    pub action_id: String,
    /// The action's own parameters. The one implemented action takes none.
    #[serde(default)]
    #[allow(dead_code)]
    pub body: Map<String, Value>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PeripheralActionResult {
    pub peripheral_id: String,
    pub action_id: String,
    pub ok: bool,
    pub dispatched_at: String,
    pub message: String,
}

/// `POST /api/v1/peripherals/{peripheral_id}/action`.
#[allow(clippy::result_large_err)]
pub async fn act(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<PeripheralActionRequest>,
) -> Result<Json<PeripheralActionResult>, Response> {
    let registry = registry_of(&state).await;
    let Some(manifest) = registry.as_ref().and_then(|r| r.get(&id)) else {
        return Err(not_found(&id));
    };
    let action = request.action_id;
    if !manifest.actions.iter().any(|a| a.id == action) {
        let mut declared: Vec<&str> = manifest.actions.iter().map(|a| a.id.as_str()).collect();
        declared.sort_unstable();
        return Err(refused(
            StatusCode::BAD_REQUEST,
            json!({
                "code": "E_ACTION_NOT_DECLARED",
                "peripheral_id": id,
                "action_id": action,
                "declared_actions": declared,
            }),
        ));
    }
    if !dispatchable(&id, &action) {
        return Err(
            ApiError::coded(StatusCode::NOT_IMPLEMENTED, "E_ACTION_NOT_SUPPORTED")
                .message("this action has no implementation on this agent")
                .with("peripheral_id", id)
                .with("action_id", action)
                .into_response(),
        );
    }
    // A ground station's radio runs in its receive unit.
    let unit = match node_profile(&state).as_str() {
        "ground-station" => "ados-wfb-rx",
        _ => "ados-wfb",
    };
    restart_radio(unit).await?;
    tracing::info!(peripheral = %id, %action, unit, "peripheral action dispatched");
    Ok(Json(PeripheralActionResult {
        peripheral_id: id,
        action_id: action,
        ok: true,
        dispatched_at: crate::routes::setup::now_iso(),
        message: format!("{unit} restarted"),
    }))
}

/// Restart the radio unit, only from its settled active state: a restart on
/// top of a stop in progress would undo it. The armed interlock in front has
/// already refused it while the vehicle is armed.
#[allow(clippy::result_large_err)]
async fn restart_radio(unit: &str) -> Result<(), Response> {
    if !on_path("systemctl").await {
        return Err(failed(
            StatusCode::CONFLICT,
            "E_SYSTEMCTL_MISSING",
            "systemctl unavailable on this host",
        ));
    }
    let probe = run(
        "systemctl",
        &["is-active", unit],
        &[],
        Duration::from_secs(5),
    )
    .await;
    let state = match &probe {
        RunOutcome::Exited { stdout, .. } => stdout.trim(),
        _ => {
            return Err(failed(
                StatusCode::INTERNAL_SERVER_ERROR,
                "E_PROBE_FAILED",
                "the radio unit's state could not be read",
            ))
        }
    };
    if state != "active" {
        return Err(refused(
            StatusCode::CONFLICT,
            json!({
                "code": "E_UNIT_NOT_RUNNING",
                "unit": unit,
                "state": if state.is_empty() { "unknown" } else { state },
                "message": "The wfb radio service is not in the stable active state. \
                            Restart cannot proceed.",
            }),
        ));
    }
    let failure = |message: String| {
        failed(
            StatusCode::INTERNAL_SERVER_ERROR,
            "E_RESTART_FAILED",
            message,
        )
    };
    let restart = run(
        "systemctl",
        &["restart", unit],
        &[],
        Duration::from_secs(15),
    )
    .await;
    match &restart {
        o if o.success() => Ok(()),
        RunOutcome::Exited { code, stderr, .. } => Err(failure(match stderr.trim() {
            "" => format!("systemctl exited {}", code.unwrap_or(-1)),
            text => text.to_string(),
        })),
        RunOutcome::TimedOut => Err(failed(
            StatusCode::GATEWAY_TIMEOUT,
            "E_RESTART_TIMEOUT",
            format!("systemctl restart {unit} timed out"),
        )),
        other => Err(failure(format!("systemctl restart {unit}: {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::recording_route_tests::state_for_profile;
    use ados_control_core::state::NodePaths;

    const RADIO: &str = "id: ados.rtl8812eu-radio\ndisplay_name: Radio\ntransport: usb\n\
        match: {vid: 'dead', pid: 'beef'}\nactions:\n\
        - {id: restart_radio, display_name: Restart}\n\
        - {id: paint_it, display_name: Paint}\n";

    fn state() -> (tempfile::TempDir, AppState) {
        let (dir, app) = state_for_profile("drone");
        let etc_dir = dir.path().join("etc");
        std::fs::create_dir_all(etc_dir.join("peripherals")).unwrap();
        std::fs::write(etc_dir.join("peripherals/radio.yaml"), RADIO).unwrap();
        let paths = NodePaths {
            etc_dir,
            ..(*app.paths).clone()
        };
        (dir, app.with_node_paths(paths))
    }

    async fn body(resp: Response) -> (u16, Value) {
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn act_on(state: &AppState, id: &str, action: &str) -> (u16, Value) {
        let request = PeripheralActionRequest {
            action_id: action.into(),
            body: Map::new(),
        };
        let out = act(State(state.clone()), Path(id.into()), Json(request)).await;
        body(out.expect_err("refused")).await
    }

    #[tokio::test]
    async fn the_listing_offers_only_the_actions_that_run() {
        let (_dir, state) = state();
        let list = serde_json::to_value(list(State(state.clone())).await.0).unwrap();
        assert_eq!(list["count"], 1);
        let radio = &list["peripherals"][0];
        assert_eq!(radio["actions"].as_array().unwrap().len(), 1);
        assert_eq!(radio["actions"][0]["id"], "restart_radio");
        assert_eq!(radio["match"]["vid"], "dead");
        assert_eq!(radio["connected"], false);
        assert_eq!(radio["last_seen"], Value::Null);
        let endpoint = "/api/v1/peripherals/ados.rtl8812eu-radio";
        assert_eq!(radio["status_endpoint"], endpoint);
        let one = get(State(state), Path(RADIO_PERIPHERAL.into())).await;
        assert_eq!(serde_json::to_value(one.unwrap().0).unwrap(), *radio);
    }

    #[tokio::test]
    async fn what_cannot_be_done_is_refused_with_its_own_code() {
        let (_dir, state) = state();
        let (status, reply) = act_on(&state, "nope", "x").await;
        assert_eq!(status, 404);
        assert_eq!(reply["detail"]["code"], "E_PERIPHERAL_NOT_FOUND");
        let (status, reply) = act_on(&state, RADIO_PERIPHERAL, "x").await;
        assert_eq!(status, 400);
        let declared = json!(["paint_it", "restart_radio"]);
        assert_eq!(reply["detail"]["declared_actions"], declared);
        let (status, reply) = act_on(&state, RADIO_PERIPHERAL, "paint_it").await;
        assert_eq!(status, 501);
        assert_eq!(reply["detail"]["error"]["code"], "E_ACTION_NOT_SUPPORTED");

        let config = |id: &str| configure(State(state.clone()), Path(id.into()), Json(Map::new()));
        assert_eq!(body(config("nope").await).await.0, 404);
        let (status, reply) = body(config(RADIO_PERIPHERAL).await).await;
        assert_eq!(status, 501);
        assert_eq!(reply["detail"]["error"]["code"], "E_NOT_SUPPORTED");
        assert_eq!(reply["detail"]["error"]["peripheral_id"], RADIO_PERIPHERAL);
    }
}
