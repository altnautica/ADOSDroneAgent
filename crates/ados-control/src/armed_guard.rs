//! The armed interlock: refuse the actions that can drop the aircraft's link or
//! change how it flies while the vehicle is armed.
//!
//! The covered actions, each of which either cuts the command, telemetry, video
//! or RC link or changes flight behaviour:
//!
//! - rebooting the companion and restarting the supervisor;
//! - restarting a link-carrying unit (a unit-table row with `drops_link`),
//!   directly or through a peripheral action;
//! - hopping the radio channel, changing its TX power, unpairing a radio, and
//!   opening a local radio bind;
//! - changing the node's profile or role, and a ground-station factory reset;
//! - unpairing the node from its ground control station;
//! - enrolling or disabling MAVLink signing on the flight controller;
//! - choosing the ground station's primary gamepad (it moves the RC input);
//! - a flight-controller parameter write and an RC-module parameter write;
//! - joining, leaving or forgetting a Wi-Fi network, re-tagging an adapter's
//!   MAC, and the ground station's AP, fleet-router, uplink-share, client,
//!   ethernet and mesh writes;
//! - installing, enabling, disabling or removing a plugin, and granting or
//!   revoking one of its permissions (a plugin may feed pose or setpoints to
//!   the flight controller, and a revoke takes effect at once);
//! - body-scoped: `POST /api/v1/setup/apply` carrying a `profile`, `wfb`,
//!   `network` or `regulatory` section; `PUT /api/config` of a profile, role,
//!   radio, regulatory or flight-controller link key (`mavlink.source`,
//!   `serial_port`, `baud_rate`, `system_id`, `component_id`), one that turns
//!   `swarm.enabled` on (turning it off is not guarded), or any write whose
//!   side effects would stop or restart a link-carrying unit (a dry run of the
//!   write decides, so no key list has to follow the effects); and
//!   `POST /api/video/config` carrying a link-tuning knob (FEC, MCS, preset,
//!   link tier, adaptive switch).
//!
//! While the vehicle is armed each one answers `409` with
//! `{"error":"E_ARMED","message":"Vehicle is armed","override":"force"}` unless
//! the caller sets the override: `"force": true` in the JSON body, or
//! `?force=1` in the query (the form for bodiless methods). The two Wi-Fi join
//! routes take only the query form: their own body `force` answers a different
//! question (take the radio from the access point), so it never overrides.
//!
//! The guard is one router layer in front of every route. Matching is by method
//! plus the decoded request path. The body is read only when the vehicle counts
//! as armed and the query carries no override, and it is forwarded unchanged.
//!
//! The armed source is the router's vehicle-state snapshot, judged by
//! [`ados_protocol::armed::judgement::VehicleArmed`]: on a ground station the drones it
//! relays and a flight controller of its own, elsewhere the node's own flight
//! controller. A ground station also takes the word of every drone on its
//! hotspot ([`hotspot_drone_armed`]). A snapshot older than
//! [`ados_protocol::armed::ARMED_STATE_MAX_AGE`],
//! or none at all, proves nothing about the vehicle, so the node is then
//! treated as armed. Profiles that carry no vehicle (no MAVLink router runs
//! there) are not guarded.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::routes::config_rw::drops_a_link;
use ados_control_core::state::AppState;

use ados_control_gs::routes::gs_fleet_members::hotspot_drone_armed;
use ados_protocol::armed::judgement::VehicleArmed;

/// What the layer reads: the node's state, the armed judgement it shares with
/// the radio applier, and whether a ground station's hotspot drone is armed.
#[derive(Clone)]
pub struct ArmedGuardState {
    pub(crate) app: AppState,
    vehicle: VehicleArmed,
    hotspot_armed: fn() -> bool,
}

impl ArmedGuardState {
    pub fn new(app: AppState, vehicle: VehicleArmed) -> Self {
        Self {
            app,
            vehicle,
            hotspot_armed: hotspot_drone_armed,
        }
    }
}

/// The largest body the guard reads to look for the override. Every guarded
/// route takes a small JSON object.
const OVERRIDE_BODY_LIMIT: usize = 64 * 1024;

/// Exact `(method, path)` pairs refused while armed.
const GUARDED_EXACT: &[(&str, &str)] = &[
    // Companion reboot and power-off, and the supervisor restart that cycles
    // every service.
    ("POST", "/api/v1/setup/reboot"),
    ("POST", "/api/v1/setup/shutdown"),
    ("POST", "/api/v1/system/restart-supervisor"),
    // Ground-station factory reset and the profile and role changes.
    ("POST", "/api/v1/ground-station/factory-reset"),
    ("POST", "/api/v1/setup/profile"),
    ("PUT", "/api/v1/ground-station/role"),
    // Radio channel hop and TX power, on the drone and the ground station.
    ("POST", "/api/wfb/channel"),
    ("PUT", "/api/wfb/tx-power"),
    ("PUT", "/api/v1/ground-station/wfb"),
    // Radio unpair: the drone's own and the station-wide one.
    ("POST", "/api/wfb/pair/unpair"),
    ("DELETE", "/api/v1/ground-station/wfb/pair"),
    // Unpairing cuts the ground control station off the vehicle.
    ("POST", "/api/pairing/unpair"),
    // A local bind stops the normal radio unit for the bind window.
    ("POST", "/api/wfb/pair/local-bind"),
    // Flight-controller link signing.
    ("POST", "/api/mavlink/signing/enroll-fc"),
    ("POST", "/api/mavlink/signing/disable-on-fc"),
    // RC-module parameter write on the transmit lane.
    ("POST", "/api/v1/ground-station/crsf/params"),
    // Choosing the primary gamepad moves the RC input to another controller.
    ("PUT", "/api/v1/ground-station/gamepads/primary"),
    // Remapping the RC transmitter's sticks or switches.
    ("PUT", "/api/v1/ground-station/input/rc"),
    // Leaving the Wi-Fi client network.
    ("DELETE", "/api/v1/network/client"),
    // Ground-station network and mesh writes.
    ("PUT", "/api/v1/ground-station/network/ap"),
    ("PUT", "/api/v1/ground-station/network/fleet-router"),
    ("PUT", "/api/v1/ground-station/network/share_uplink"),
    ("PUT", "/api/v1/ground-station/network/client/join"),
    ("PUT", "/api/v1/ground-station/network/ethernet"),
    ("PUT", "/api/v1/ground-station/mesh/config"),
    ("PUT", "/api/v1/ground-station/mesh/gateway_preference"),
    // Plugin installs (an install replaces a running plugin).
    ("POST", "/api/plugins/install"),
    ("POST", "/api/plugins/install_from_url"),
    ("POST", "/api/plugins/install_builtin"),
    // A detector change or reset restarts the vision service, dropping the
    // detections, depth and follow lock the flight may rely on.
    ("PUT", "/api/vision/detector"),
    ("DELETE", "/api/vision/detector"),
];

/// Whether restarting `unit` drops the command, telemetry, video, RC, mesh,
/// access-point or cloud link: the unit table's `drops_link` column. The name
/// is normalized the way the restart route normalizes it (a bare `wfb` is
/// `ados-wfb`), so the guard and the route always judge the same unit.
fn restart_drops_link(unit: &str) -> bool {
    let unit = unit.strip_suffix(".service").unwrap_or(unit);
    let found = if unit.starts_with("ados-") {
        ados_protocol::units::find(unit)
    } else {
        ados_protocol::units::find(&format!("ados-{unit}"))
    };
    found.is_some_and(|u| u.drops_link)
}

/// Config keys whose write switches the profile or role, retunes the radio or
/// its regulatory domain, or changes the flight-controller link (its transport,
/// port, baud rate, or the agent's MAVLink identity on it). A key covers all
/// that is under it. These take effect at a restart or in another process; a
/// write that itself stops or restarts a unit is caught by its effects
/// ([`drops_a_link`]).
const GUARDED_CONFIG_KEYS: &[&str] = &[
    "agent.profile",
    "ground_station.role",
    "video.wfb.channel",
    "video.wfb.tx_power_dbm",
    "video.wfb.mcs_index",
    "network.regulatory",
    "lora.region",
    "mavlink.source",
    "mavlink.serial_port",
    "mavlink.baud_rate",
    "mavlink.system_id",
    "mavlink.component_id",
];

/// Setup-apply sections that restart the supervisor or retune a link.
const GUARDED_APPLY_SECTIONS: &[&str] = &["profile", "wfb", "network", "regulatory"];

fn apply_body_is_guarded(body: &Value) -> bool {
    GUARDED_APPLY_SECTIONS
        .iter()
        .any(|section| body.get(*section).is_some_and(|v| !v.is_null()))
}

/// Config switches refused only when the write turns them on: enabling the
/// swarm layer hands an aircraft in guided flight to its velocity setpoints
/// within seconds, while turning it off must work at any moment.
const GUARDED_CONFIG_ENABLES: &[&str] = &["swarm.enabled"];

/// Whether a config write touches `path` or anything under it.
fn writes_under(body: &Value, path: &str) -> bool {
    let names_a_child = body
        .get("key")
        .and_then(Value::as_str)
        .and_then(|key| key.strip_prefix(path))
        .is_some_and(|rest| rest.starts_with('.'));
    names_a_child || written_at(body, path).is_some()
}

/// The value a config write puts at the dotted `path`: the write's own value
/// when it names `path`, the nested one when it writes a parent object or (with
/// no `key`) a whole document.
fn written_at<'a>(body: &'a Value, path: &str) -> Option<&'a Value> {
    let (root, rest) = match body.get("key").and_then(Value::as_str) {
        None => (body, path),
        Some(key) => {
            let rest = path.strip_prefix(key)?;
            if rest.is_empty() {
                return body.get("value").or(Some(&Value::Null));
            }
            (body.get("value")?, rest.strip_prefix('.')?)
        }
    };
    rest.split('.').try_fold(root, |node, part| node.get(part))
}

/// Whether `value` reads as on, by the coercion the config route applies.
fn turns_on(value: &Value) -> bool {
    ados_config::schema::coerce(value, &json!({ "type": "boolean" })) == Ok(Value::Bool(true))
}

/// Whether a config write touches a guarded key: the single `{key, value}`
/// form, or any entry of the `{changes: [...]}` form. The body itself is judged
/// either way, so a body mixing the two hides nothing.
fn config_body_is_guarded(body: &Value) -> bool {
    config_write_is_guarded(body)
        || body
            .get("changes")
            .and_then(Value::as_array)
            .is_some_and(|changes| changes.iter().any(config_write_is_guarded))
}

fn config_write_is_guarded(body: &Value) -> bool {
    GUARDED_CONFIG_KEYS
        .iter()
        .any(|path| writes_under(body, path))
        || GUARDED_CONFIG_ENABLES
            .iter()
            .any(|path| written_at(body, path).is_some_and(turns_on))
}

/// A LoRa write that changes the region (the plan the lane transmits under).
fn lora_body_is_guarded(body: &Value) -> bool {
    body.get("region").is_some()
}

/// The link-tuning knobs of `POST /api/video/config` that retune the running
/// radio (FEC, MCS, preset, link tier, adaptive switch). A body carrying only
/// `bitrate_kbps` (refused by the route anyway) or nothing is not guarded.
const VIDEO_CONFIG_LINK_FIELDS: &[&str] = &["fec_k", "fec_n", "mcs", "preset", "auto", "tier_idx"];

fn video_config_body_is_guarded(body: &Value) -> bool {
    VIDEO_CONFIG_LINK_FIELDS
        .iter()
        .any(|field| body.get(*field).is_some_and(|v| !v.is_null()))
}

/// The body predicate for a route guarded only for some bodies.
fn body_rule(method: &str, path: &str) -> Option<fn(&Value) -> bool> {
    match (method, trim_trailing_slash(path)) {
        ("POST", "/api/v1/setup/apply") => Some(apply_body_is_guarded),
        ("PUT", "/api/config") => Some(config_body_is_guarded),
        ("PUT", "/api/v1/lora") => Some(lora_body_is_guarded),
        ("POST", "/api/video/config") => Some(video_config_body_is_guarded),
        _ => None,
    }
}

/// Whether the request is a config write, whose effects are judged too.
fn is_config_write(method: &str, path: &str) -> bool {
    method == "PUT" && trim_trailing_slash(path) == "/api/config"
}

/// [`drops_a_link`] off the reactor: it reads and parses the config.
async fn config_write_drops_a_link(app: &AppState, body: Value) -> bool {
    let config = app.pairing_paths.config.clone();
    tokio::task::spawn_blocking(move || drops_a_link(&config, &body))
        .await
        .unwrap_or(true)
}

fn trim_trailing_slash(path: &str) -> &str {
    path.strip_suffix('/')
        .filter(|p| !p.is_empty())
        .unwrap_or(path)
}

/// Whether `method` on the decoded `path` is an action the interlock covers
/// regardless of its body.
pub fn is_guarded(method: &str, path: &str) -> bool {
    let path = trim_trailing_slash(path);
    if GUARDED_EXACT
        .iter()
        .any(|(m, p)| *m == method && *p == path)
    {
        return true;
    }
    match method {
        "DELETE" => {
            // Taking a drone out of the fleet.
            single_segment_after(path, "/api/v1/ground-station/fleet/members/").is_some()
                // Forgetting a saved network, and a MAC re-tag's removal.
                || any_depth_after(path, "/api/v1/network/client/").is_some()
                || any_depth_after(path, "/api/v1/network/mac/").is_some()
                // Forgetting a paired Bluetooth device: it may be the
                // controller carrying the RC input.
                || single_segment_after(path, "/api/v1/ground-station/bluetooth/").is_some()
                // Removing a plugin, and revoking one of its permissions.
                || single_segment_after(path, "/api/plugins/").is_some()
                || plugin_permission_revoke(path)
        }
        "PUT" => any_depth_after(path, "/api/v1/network/client/").is_some(),
        "POST" => {
            // A flight-controller parameter write.
            if single_segment_after(path, "/api/params/").is_some() {
                return true;
            }
            // A MAC re-tag.
            if any_depth_after(path, "/api/v1/network/mac/").is_some() {
                return true;
            }
            // Enabling or disabling a plugin, or granting it a permission.
            if let Some(rest) = path.strip_prefix("/api/plugins/") {
                if let Some((id, verb)) = rest.split_once('/') {
                    if !id.is_empty() && matches!(verb, "enable" | "disable" | "grant") {
                        return true;
                    }
                }
            }
            // A peripheral action (a radio restart among them).
            if let Some(rest) = path.strip_prefix("/api/v1/peripherals/") {
                if rest
                    .strip_suffix("/action")
                    .is_some_and(|id| !id.is_empty() && !id.contains('/'))
                {
                    return true;
                }
            }
            // A unit restart that drops a link.
            path.strip_prefix("/api/services/")
                .and_then(|rest| rest.strip_suffix("/restart"))
                .filter(|unit| !unit.contains('/'))
                .is_some_and(|unit| {
                    restart_drops_link(unit.strip_suffix(".service").unwrap_or(unit))
                })
        }
        _ => false,
    }
}

/// The one path segment after `prefix`, when `path` is exactly `prefix` plus a
/// non-empty segment.
fn single_segment_after<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    path.strip_prefix(prefix)
        .filter(|seg| !seg.is_empty() && !seg.contains('/'))
}

/// The non-empty remainder after `prefix`, at any depth.
fn any_depth_after<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    path.strip_prefix(prefix).filter(|rest| !rest.is_empty())
}

/// `/api/plugins/{id}/perms/{permission}`: one plugin permission's revoke.
fn plugin_permission_revoke(path: &str) -> bool {
    path.strip_prefix("/api/plugins/")
        .and_then(|rest| rest.split_once("/perms/"))
        .is_some_and(|(id, perm)| {
            !id.is_empty() && !id.contains('/') && !perm.is_empty() && !perm.contains('/')
        })
}

/// Whether the query string carries `force=1` (or `force=true`).
pub(crate) fn query_forces(query: Option<&str>) -> bool {
    query.is_some_and(|q| {
        q.split('&')
            .any(|pair| matches!(pair, "force=1" | "force=true"))
    })
}

/// The routes whose body `force` is their own option, not the armed override.
const BODY_FORCE_IS_NOT_THE_OVERRIDE: &[&str] = &[
    "/api/v1/network/client/join",
    "/api/v1/ground-station/network/client/join",
];

/// Whether a parsed JSON body carries `"force": true`.
fn body_forces(body: Option<&Value>) -> bool {
    body.and_then(|v| v.get("force").and_then(Value::as_bool)) == Some(true)
}

/// The refusal every guarded action answers while armed.
pub fn armed_refusal() -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "E_ARMED",
            "message": "Vehicle is armed",
            "override": "force",
        })),
    )
        .into_response()
}

/// Whether an action that drops a link is refused now, absent the override.
pub(crate) fn refuses_now(guard: &ArmedGuardState) -> bool {
    // The profile comes from the cached config snapshot, so a guarded request
    // does not parse `config.yaml` on the reactor.
    let ground_station = match ados_control_core::vehicle_guard::node_profile(&guard.app).as_str() {
        "drone" => false,
        "ground-station" => true,
        // No vehicle here, so no router whose state could name one.
        _ => return false,
    };
    (ground_station && (guard.hotspot_armed)())
        || guard
            .vehicle
            .refuses(ground_station, guard.app.state.snapshot_at())
}

/// The router layer. See the module docs.
pub async fn armed_guard(
    State(guard): State<ArmedGuardState>,
    request: Request,
    next: Next,
) -> Response {
    let raw_path = request.uri().path();
    let path =
        ados_control_core::auth::decision_path(raw_path).unwrap_or_else(|_| raw_path.to_string());
    let method = request.method().as_str();
    let rule = body_rule(method, &path);
    if !is_guarded(method, &path) && rule.is_none() {
        return next.run(request).await;
    }
    if query_forces(request.uri().query()) {
        return next.run(request).await;
    }
    if !refuses_now(&guard) {
        return next.run(request).await;
    }

    let body_may_override = !BODY_FORCE_IS_NOT_THE_OVERRIDE.contains(&trim_trailing_slash(&path));
    let config_write = is_config_write(method, &path);
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, OVERRIDE_BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return ados_control_core::routes::detail(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body too large for this action.",
            )
        }
    };
    let parsed = serde_json::from_slice::<Value>(&bytes).ok();
    let rule_matches = match (rule, parsed.as_ref()) {
        (Some(predicate), Some(value)) => predicate(value),
        // A body rule with an unparseable body: the route itself rejects it.
        (Some(_), None) => false,
        (None, _) => true,
    };
    if !(body_may_override && body_forces(parsed.as_ref())) {
        let refused = rule_matches
            || match parsed {
                Some(body) if config_write => config_write_drops_a_link(&guard.app, body).await,
                _ => false,
            };
        if refused {
            return armed_refusal();
        }
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

#[cfg(test)]
pub(crate) mod tests;
