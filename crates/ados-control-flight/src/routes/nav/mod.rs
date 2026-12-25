//! The host-owned navigation and live-map surface:
//!
//! * `WS /api/v1/nav/stream` (ticket scope [`SCOPE_NAV_STREAM`]): frames
//!   `{kind: pose|scan|nav|follow|map|pilot|obstacles|ar|depth|surfaces, ts_ms, data}`,
//!   each kind at most 20 Hz,
//!   latest wins, plus `{kind: "follow_event", ts_ms, topic, data}` for
//!   `follow.reacquired`, `follow.lost` and `follow.stopped`.
//! * `GET /api/v1/nav/status[?view=<camera_id>:<layer,…>][&kinds=<kind,…>]`:
//!   the latest of each kind as `{ts_ms, age_ms, data}`, `null` for a kind
//!   nothing has published, `follow_event` (the newest one, with its `topic`),
//!   plus `view_demand` (the union of the live view leases). `kinds` keeps
//!   only the entries it names, for a client polling over a radio relay.
//!
//! Host modules publish the kinds `pilot`, `obstacles`, `ar`, `depth` and
//! `surfaces` through [`NavHub::ingest_host`](ados_control_core::nav::NavHub::ingest_host).
//! A stream client sends `{"type":"view","camera_id","layers":[…]}` to lease
//! the camera and overlay layers it shows (see [`ados_control_core::nav`]); it
//! then receives `ar`, `depth`, `surfaces` and the per-camera part of
//! `obstacles` for that camera only.
//! * `GET /api/v1/mission`: the router's mission mirror and the live mission
//!   state (see [`mission`]).
//! * `GET /api/v1/map/live?since=<seq>`: the live occupancy tiles changed after
//!   `seq`.
//!
//! The sources are plugin event-bus topics: the Navigation extension's pose,
//! scan, occupancy, map-status and `plugin.navigation.state` topics, and
//! follow-me's `follow.state` and follow events. They reach this process over
//! the plugin host's event export ([`ados_control_core::ipc::plugin_events_client`]),
//! so the operator surfaces read navigation without loading an extension UI.
//! `data` is the source payload verbatim, except that the `nav` kind gains
//! `pose_age_ms` (number or `null`), Navigation's pose age from its
//! `navigation` telemetry channel (see [`ados_control_core::nav::pose_age`]).

mod mission;
mod stream;

#[cfg(test)]
mod tests;

pub use mission::{get_mission, mission_body, MIRROR_FILE};

use ados_protocol::pairing_posture::CallerClass;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Extension, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::Json;
use serde::Deserialize;
use serde_json::Value;

use ados_control_core::routes::ws::{caller_of, decide_ws_auth, upgrade_with, ws_reject};
use ados_control_core::routes::ws_ticket::SCOPE_NAV_STREAM;
use ados_control_core::state::AppState;

/// The `GET /api/v1/nav/status` query.
#[derive(Debug, Default, Deserialize)]
pub struct NavStatusQuery {
    /// A polling client's view lease, `<camera_id>:<layer,…>`. Each request
    /// refreshes it; the per-camera kinds are narrowed to it.
    #[serde(default)]
    pub view: Option<String>,
    /// The entries to answer with, comma-separated; absent means all of them.
    #[serde(default)]
    pub kinds: Option<String>,
}

/// `GET /api/v1/nav/status[?view=<camera_id>:<layer,…>][&kinds=<kind,…>]`.
pub async fn get_nav_status(
    State(state): State<AppState>,
    Query(query): Query<NavStatusQuery>,
) -> Json<Value> {
    let (view, kinds) = (query.view.as_deref(), query.kinds.as_deref());
    Json(state.nav.status_body_of(view, kinds))
}

/// The `GET /api/v1/map/live` query.
#[derive(Debug, Deserialize)]
pub struct MapLiveQuery {
    /// The seq the client already holds; absent means "everything".
    #[serde(default)]
    pub since: u64,
}

/// `GET /api/v1/map/live?since=<seq>`.
pub async fn get_map_live(
    State(state): State<AppState>,
    Query(query): Query<MapLiveQuery>,
) -> Json<Value> {
    Json(state.nav.map_live_body(query.since))
}

/// `WS /api/v1/nav/stream`. The upgrade bypasses the HTTP key gate (a browser
/// cannot set a header on it), so the handshake is authenticated here exactly
/// like the ground-station streams: a header key, or a one-shot ticket minted
/// for [`SCOPE_NAV_STREAM`]. Served on every profile.
pub async fn ws_nav_stream(
    State(state): State<AppState>,
    headers: HeaderMap,
    caller: Option<Extension<CallerClass>>,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = decide_ws_auth(&state, &headers, SCOPE_NAV_STREAM, caller_of(caller));
    let Some((ws, auth)) = upgrade_with(ws, auth) else {
        return ws_reject();
    };
    let hub = state.nav.clone();
    ws.on_upgrade(move |socket| stream::nav_stream_loop(socket, hub, auth))
}
