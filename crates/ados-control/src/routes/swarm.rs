//! The swarm neighbour table and the fleet orders.
//!
//! `GET /api/swarm/neighbors` serves the table `ados-swarmbus` publishes on
//! `/run/ados/swarm.sock`: every node in this fleet that this node currently hears,
//! with its position, velocity, condition bits, active mode-precedence level, beacon
//! age and signal.
//!
//! **Profile-agnostic on purpose.** The same route answers on a drone and on a
//! ground station, and that is the whole decentralization proof: query a drone with
//! the ground station powered off and it still lists every other drone. A route that
//! only existed on the ground station would be a fan-out, not a bus.
//!
//! Guaranteed 200. When the bus has published nothing — an absent socket, a profile
//! that does not run it, a radio that has not come up — the body is the degraded
//! shape from [`ados_swarmbus::publish::empty_payload`]: an empty neighbour array,
//! zeroed counters, and `fleet_id`/`slot` as **null**. Null rather than the config
//! defaults, because a reader cannot know the fleet identity of a service that is
//! not running, and reporting `1`/`0` would make an unprovisioned node
//! indistinguishable from a correctly-provisioned fleet-1 node with no neighbours.
//!
//! The shape is normalised through the producer crate rather than re-projected here,
//! so a published payload from a skewed agent build still answers for every key
//! Mission Control's beacon store requires.
//!
//! `POST /api/swarm/stop`, `/api/swarm/resume` and `/api/swarm/directive` hand an
//! order to the bus's command socket, which broadcasts it to the fleet under its
//! key. The answer says what was issued, never what arrived: a slot holds an order
//! once its own row in the table says so.
//!
//! **Freshness.** The bus republishes at least at the beacon rate, but the table this front
//! holds is never cleared when the bus goes quiet, and every row's `age_ms` is
//! frozen at the moment it stopped. So the route ages the table by its arrival
//! time and serves it only within the bus's own neighbour-stale bound. Every body
//! carries `table_state` (`fresh` | `stale` | `absent`) and `table_age_ms` (how
//! long ago the table last arrived; `null` when none ever did). A stale table is
//! reported as stale with the degraded body, never served as if it were current.

use std::path::Path;
use std::time::Duration;

use ados_protocol::paths::swarm_cmd_sock;
use ados_swarmbus::publish::normalise_payload;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use ados_control_core::config::load_config_object;
use ados_control_core::ipc::cmd;
use ados_control_core::state::AppState;

/// How old the held table may be and still be served: the bus's own bound for a
/// neighbour it has stopped hearing.
pub const TABLE_STALE_AFTER: Duration = ados_swarm::NEIGHBOR_STALE;

/// What the front knows about the bus's table right now.
enum Table {
    Fresh(Value, Duration),
    Stale(Duration),
    Absent,
}

fn table(state: &AppState) -> Table {
    match state.swarm.latest() {
        Some((value, age)) if age <= TABLE_STALE_AFTER => Table::Fresh(value, age),
        Some((_, age)) => Table::Stale(age),
        None => Table::Absent,
    }
}

/// `GET /api/swarm/neighbors` → the fleet's neighbour table.
pub async fn get_neighbors(State(state): State<AppState>) -> Json<Value> {
    let (mut body, table_state, age) = match table(&state) {
        Table::Fresh(value, age) => (aged_payload(&value, age), "fresh", Some(age)),
        Table::Stale(age) => (normalise_payload(None), "stale", Some(age)),
        Table::Absent => (normalise_payload(None), "absent", None),
    };
    body["table_state"] = json!(table_state);
    body["table_age_ms"] = json!(age.map(|a| a.as_millis() as u64));
    Json(body)
}

/// The normalised table with every row's `age_ms` advanced by how long ago the
/// table arrived. Each row's age is frozen at publish time, so a table held for
/// 1.5 s would otherwise show a neighbour heard 420 ms ago as 420 ms old. A row
/// that has since gone silent becomes a ghost when it was flying and is dropped
/// when it was not, both by the bus's own rule, and `counters.neighbors_now` and
/// `ghosts_now` are recounted to match the rows served. A directive's time left
/// runs down the same way.
fn aged_payload(value: &Value, table_age: Duration) -> Value {
    let mut body = normalise_payload(Some(value));
    let elapsed = table_age.as_millis() as u64;
    let mut heard = 0;
    let mut ghosts = 0;
    if let Some(rows) = body.get_mut("neighbors").and_then(Value::as_array_mut) {
        rows.retain_mut(|row| {
            let Some(published) = row.get("age_ms").and_then(Value::as_u64) else {
                heard += 1;
                return true;
            };
            let age_ms = published.saturating_add(elapsed);
            let age = Duration::from_millis(age_ms);
            let ghost = age >= ados_swarm::NEIGHBOR_STALE;
            let airborne = row["airborne"] == json!(true);
            row["age_ms"] = json!(age_ms);
            row["ghost"] = json!(ghost);
            let kept = ados_swarm::neighbor::retained(airborne, age);
            heard += u64::from(!ghost);
            ghosts += u64::from(ghost && kept);
            kept
        });
    }
    body["counters"]["neighbors_now"] = json!(heard);
    body["counters"]["ghosts_now"] = json!(ghosts);
    if let Some(left) = body["directive"]["expires_in_ms"].as_u64() {
        if left > elapsed {
            body["directive"]["expires_in_ms"] = json!(left - elapsed);
        } else {
            body["directive"] = Value::Null;
        }
    }
    body
}

/// The `neighbors` array for `/api/status/full`, or `None` when the swarm bus has
/// published nothing recently.
///
/// `None` omits the key rather than emitting `[]`, matching how the consolidated
/// route treats every other optional block (`crsf`, `linked_peers`): an empty array
/// would claim "this node hears no neighbours", which is a different fact from "this
/// node is not running a swarm bus", and a stale table's rows would claim a fleet
/// that may no longer be there. A client that needs the counters, the freshness or
/// the degraded shape explicitly reads the dedicated route, which is guaranteed 200.
pub fn neighbors_for_full_status(state: &AppState) -> Option<Value> {
    match table(state) {
        Table::Fresh(value, age) => Some(aged_payload(&value, age)["neighbors"].clone()),
        Table::Stale(_) | Table::Absent => None,
    }
}

/// The `POST /api/swarm/directive` body.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SwarmDirectiveRequest {
    /// `hold`, `flocking` or `formation`.
    pub mode: String,
    /// `line`, `column`, `wedge`, `grid` or `circle`. The line when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formation: Option<String>,
    /// The formation spacing, metres.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spacing_m: Option<f64>,
    /// Where the group goes. It keeps its place when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<SwarmGoalPoint>,
    /// The drone slots it is for.
    pub slots: Vec<u8>,
    /// How long it holds without being issued again, 5 to 600 seconds.
    pub ttl_s: u32,
}

/// A point every aircraft of the fleet measures from the same place.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
pub struct SwarmGoalPoint {
    /// Latitude, degrees.
    pub lat: f64,
    /// Longitude, degrees.
    pub lon: f64,
    /// Altitude above mean sea level, metres.
    pub alt_msl_m: f64,
}

/// An order this node issued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SwarmOrderIssued {
    /// Always true.
    pub ok: bool,
    /// The epoch it was issued under. A slot holds it once its beacon reports this
    /// epoch or a later one.
    pub epoch: u32,
    /// Whether this node could broadcast it: a fleet key and an open radio.
    pub on_air: bool,
}

fn refused(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"error": code, "message": message}))).into_response()
}

/// UTC seconds, the least epoch an order may be issued under. A node without a set
/// clock reads low, which the bus raises above every epoch it has heard.
fn epoch_floor() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u32::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// Whether `mode` moves aircraft by their neighbours while this node's config keeps
/// that locked. Every aircraft judges its own config again and holds when it is.
fn motion_locked(mode: &str, config: &Value) -> bool {
    matches!(mode, "flocking" | "formation")
        && config.pointer("/swarm/experimental_motion") != Some(&Value::Bool(true))
}

/// Hand one order to the bus on `socket`.
#[allow(clippy::result_large_err)]
async fn issue(socket: &Path, mut request: Value) -> Result<Json<SwarmOrderIssued>, Response> {
    request["floor"] = json!(epoch_floor());
    let reply = match cmd::roundtrip(socket, &request, cmd::QUICK).await {
        Ok(reply) => reply,
        Err(e) => {
            tracing::warn!(error = ?e, "swarm_order_not_delivered");
            return Err(refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "swarm_bus_unavailable",
                "The swarm bus is not running on this node.",
            ));
        }
    };
    if let Ok(issued) = serde_json::from_value::<SwarmOrderIssued>(reply.clone()) {
        return Ok(Json(issued));
    }
    let text = |key: &str| reply.get(key).and_then(Value::as_str).unwrap_or_default();
    let status = match text("error") {
        "swarm_stop_latched" | "fleet_key_unbound" => StatusCode::CONFLICT,
        "invalid_directive" => StatusCode::UNPROCESSABLE_ENTITY,
        _ => StatusCode::BAD_GATEWAY,
    };
    Err(refused(status, text("error"), text("message")))
}

/// `POST /api/swarm/stop` latches the fleet stop. Every aircraft that hears it
/// brakes and then takes nothing more from its swarm layer until a resume. Taken on
/// a node with no radio or fleet key too, where it stops that node alone.
#[allow(clippy::result_large_err)]
pub async fn post_stop() -> Result<Json<SwarmOrderIssued>, Response> {
    issue(&swarm_cmd_sock(), json!({"cmd": "stop"})).await
}

/// `POST /api/swarm/resume` releases the fleet stop. No directive from before it
/// flies again.
#[allow(clippy::result_large_err)]
pub async fn post_resume() -> Result<Json<SwarmOrderIssued>, Response> {
    issue(&swarm_cmd_sock(), json!({"cmd": "resume"})).await
}

/// `POST /api/swarm/directive` sends the listed slots on one behaviour, shape and
/// goal. It ends by itself after `ttl_s`, so an issuer that means it to last issues
/// it again.
#[allow(clippy::result_large_err)]
pub async fn post_directive(
    State(state): State<AppState>,
    Json(directive): Json<SwarmDirectiveRequest>,
) -> Result<Json<SwarmOrderIssued>, Response> {
    let config = load_config_object(&state.pairing_paths.config);
    if motion_locked(&directive.mode, &config) {
        return Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "swarm_motion_locked",
            "formation and flocking are locked: swarm.experimental_motion is off",
        ));
    }
    issue(
        &swarm_cmd_sock(),
        json!({"cmd": "directive", "directive": directive}),
    )
    .await
}

#[cfg(test)]
mod tests;
