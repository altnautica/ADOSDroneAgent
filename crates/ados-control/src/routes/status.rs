//! Status + telemetry routes.
//!
//! Both read from the same vehicle-state snapshot the MAVLink service publishes
//! on `/run/ados/state.sock` (held by the [`StateIpcClient`](crate::ipc)), plus a
//! couple of process-level reads that have no IPC seam:
//!
//! - **`/api/status`** reports agent version, uptime, the FC connection triple,
//!   the external-binary dependency map, and the board + health blocks. The FC
//!   fields and the uptime come from the state snapshot's runtime extras; the
//!   dependency map is a `PATH` scan; **health** (CPU / memory / disk /
//!   temperature) is read from the most-recent hardware snapshots in the logging
//!   store (the continuous collector samples them, so the surface never probes
//!   the host itself), degrading to the zero-valued default when the store is
//!   unreachable; **board** (the full HAL dict) is read from the board sidecar the
//!   detector persists, degrading to an empty object when that file is absent (a
//!   fresh boot, or a host with no detector running).
//! - **`/api/telemetry`** is the vehicle-state dict with the runtime-only extras
//!   in `IPC_ONLY_KEYS` stripped. When the snapshot reports `mavlink_alive:
//!   false` the vehicle fields are withheld — they would be stale defaults — and
//!   only the agent's own diagnostics in `AGENT_DIAGNOSTIC_KEYS` are reported.
//!   A ground station has no flight controller, so that is its steady state.
//!
//!   That gate is correct for an ABSENT vehicle and was wrong for a RELAYED one.
//!   A ground station decoding another node's MAVLink off the radio holds a real
//!   reading of a real aircraft, and blanking it reported a healthy link as no
//!   link — the defect behind a dead horizon on the on-box cockpit. So when the
//!   snapshot carries a fresh `relayed_vehicle` block, its vehicle fields are
//!   projected in place of the withheld local ones, stamped
//!   `telemetry_source: "relayed"` with a `relayed_link` provenance summary.
//!   `fc_connected` and `mavlink_alive` are untouched and stay false: the
//!   vehicle is visible, not attached. A relayed reading that has gone stale is
//!   NOT projected — the lane is stamped and the fields stay blank, so a quiet
//!   aircraft never renders as a flying one.
//!
//! With no agent running (an empty snapshot, no store, no board sidecar), both
//! routes return a valid, GCS-parseable body rather than failing: status reports
//! `fc_connected:false` with a zero-valued health block and an empty board, and
//! telemetry returns `{}`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{json, Map, Value};

use ados_control_core::readings::{disk_percent, memory_percent, round1, signal_num};
use ados_control_core::state::AppState;

mod helpers;
mod perception;
mod telemetry;
pub(crate) use helpers::*;
pub(crate) use perception::*;
pub(crate) use telemetry::*;

/// The runtime-only keys the state snapshot carries alongside the vehicle state. `/api/telemetry`
/// strips them so it surfaces only the vehicle fields the GCS expects; `/api/status` reads them as
/// the FC connection triple + the service uptime + the FC-liveness detail (transport_open /
/// mavlink_alive / heartbeat_age_s / fc_source / fc_link_hint). set. `batteries` is the per-pack
/// BATTERY_STATUS list the battery engine reads and `/api/v1/battery` serves; the telemetry shape
/// keeps its single-pack `battery` block. `fc_frames_decoded` is the cumulative FC frame counter
/// the supervisor judges the router's work on. `fc_client_use` says when somebody last used the FC,
/// for a restart of it that must not get in the way. `fc_device` is the canonical
/// serial path of the FC link, read alongside `fc_port`.
const IPC_ONLY_KEYS: [&str; 17] = [
    "fc_connected",
    "fc_port",
    "fc_device",
    "fc_baud",
    "service_uptime",
    "transport_open",
    "mavlink_alive",
    "heartbeat_age_s",
    "fc_source",
    "fc_link_hint",
    "fc_command_down_gated",
    "fc_variant",
    "fc_msp_armed",
    "fc_firmware",
    "fc_frames_decoded",
    "fc_client_use",
    "batteries",
];

/// Runtime extras that describe the AGENT's own operation rather than the
/// vehicle's state.
///
/// The honesty gate in [`project_telemetry`] blanks vehicle fields when no
/// HEARTBEAT is decoding, because a stale reading rendered as live is a lie.
/// These keys are not vehicle readings — they are counters and flags the agent
/// maintains about itself, true whether or not a flight controller is attached
/// — so blanking them is backwards. A ground station never decodes a HEARTBEAT
/// at all, which left `mavlink_frame_ingest` unreadable through any HTTP
/// surface from the day it was added.
///
/// This is an ALLOWLIST on purpose. A key added to the producer's snapshot and
/// not listed here stays gated, which is the safe direction: a new vehicle
/// field must never leak past the gate, while a new counter merely stays
/// invisible until someone classifies it.
///
/// `param_generation` is here because it is the agent's own count of how many
/// times its parameter cache changed — the signal a consumer compares against its
/// last-seen value to decide whether to refetch `GET /api/params`. Withholding it
/// while the FC is down would strand every consumer on a stale map. The parameter
/// VALUES are deliberately not on the snapshot at all any more (they were ~24 KB
/// republished at 10 Hz); `GET /api/params` serves them ungated from the router's
/// on-disk cache.
///
/// `mavlink_proxy_posture` is the router's own configuration — which address
/// each direct-GCS proxy is bound to and whether a paired node's raw TCP/UDP
/// edges serve the LAN — so it answers "can a desktop ground station reach this
/// node" whether or not a flight controller is attached.
///
/// `swarm` is what this node takes part in (the behaviour, its table's hash) and
/// the return heights its autopilot and its slot give it: configuration and the
/// onboard layer's own word, not vehicle readings. The neighbour table itself is
/// served from `/run/ados/swarm.sock` via `GET /api/swarm/neighbors`.
///
/// `swarm_precedence` and `swarm_emergency` are here for a sharper version of the
/// same reason. They are what the onboard-autonomy layer says about ITSELF — which
/// control layer is actually flying the aircraft, and whether its separation layer
/// has taken over — not readings off the vehicle. Gating them would blank the
/// operator's only truthful view of mode precedence on a ground station, and
/// mode-transition ambiguity is precisely the failure that field exists to prevent:
/// a blank is indistinguishable from `hold`, which would read as "nothing has
/// intervened" at exactly the moment something has.
///
/// `uplink_blocked_sysid_conflict` is the ground station's count of operator
/// frames it refused because the system id they name is not the one aircraft's
/// they can be for (two may use the same one), and `uplink_blocked_standby` its count of operator frames it
/// refused while a phone held the fleet's uplink. A ground station never
/// decodes a HEARTBEAT of its own, so the gate would otherwise blank the one
/// number that explains why a command did not go out.
///
/// `agent_commands_unsigned_rejected_risk`, `agent_signing` and
/// `injector_arbitration` are the router's verdicts about its own command path
/// (whether the FC will drop the agent's unsigned frames, whether the agent
/// signs its own frames, and whether the FC-write arbiter is active), so they
/// stay visible while the FC link is down.
///
/// `visor_flight_frames_dropped` is the router's count of client frames it
/// refused to forward because this node is a visor; it describes the agent's
/// own command path.
///
/// `pilot_downlink` is the drone router's tally of pilot states it sent to
/// the ground over the aux link, dropped as oversized, or failed to send; it
/// explains a ground's silent pilot link whether or not the FC is heard.
///
/// `proxy_lagged_frames` counts, per direct-GCS edge, the frames a slow
/// consumer missed; on a ground station those are the relayed vehicle's.
///
/// `stick_sources` names the client connection whose sticks each vehicle
/// takes and `stick_frames_dropped` counts the other clients' stick frames;
/// both describe who the router listens to, not the vehicle.
///
/// `client_frames_undelivered` counts, per client edge, the frames that never
/// reached the flight controller, and `fc_command_acks_missing` the router's
/// own commands it never acknowledged; both matter most while the FC link is
/// failing.
///
/// `fleet_lan` is the ground station's own tally of its hotspot MAVLink links,
/// one per drone: which are up and the commands that never left on them.
///
/// Disjoint from [`IPC_ONLY_KEYS`] by construction; a test pins that.
const AGENT_DIAGNOSTIC_KEYS: [&str; 32] = [
    "agent_commands_unsigned_rejected_risk",
    "agent_signing",
    "aux_mavlink_tee",
    "aux_rpc",
    "aux_uplink_partial_dropped",
    "aux_uplink_queue_full_dropped",
    "client_frames_undelivered",
    "fc_command_acks_missing",
    "fc_reachable",
    "fleet_lan",
    "injector_arbitration",
    "ipc_mavlink_drops",
    "ipc_state_drops",
    "mavlink_frame_ingest",
    "mavlink_proxy_posture",
    "param_cached_count",
    "param_expected_count",
    "param_generation",
    "param_priming",
    "param_sweep_send_failed",
    "param_sweep_timed_out",
    "pilot_downlink",
    "proxy_lagged_frames",
    "stick_frames_dropped",
    "stick_sources",
    "swarm",
    "swarm_emergency",
    "swarm_precedence",
    "uplink_blocked_standby",
    "uplink_blocked_sysid_conflict",
    "video_tier",
    "visor_flight_frames_dropped",
];

/// External binaries the video pipeline may use, checked by presence on `PATH`:
/// the media server, then the encoder and capture tools. `/api/status` reports
/// `{name: found}`; `/api/video` reports `{name: {found, path}}` over the same
/// list.
pub(crate) const VIDEO_DEPENDENCIES: [&str; 5] = [
    "mediamtx",
    "ffmpeg",
    "rpicam-vid",
    "v4l2-ctl",
    "gst-launch-1.0",
];

/// The `GET /api/status` body. The body mixes snake_case and camelCase keys,
/// so each camelCase field carries its own rename. `board` is the HAL board
/// dict the detector persists (its shape belongs to the detector); the camera
/// and reconciler sidecar folds, whose key sets depend on what is fresh on the
/// node, ride in the flattened `extras` map.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AgentStatus {
    pub(crate) version: String,
    /// The service uptime from the router snapshot, else the process uptime.
    #[schemars(with = "f64")]
    pub(crate) uptime_seconds: Value,
    pub(crate) profile: String,
    /// The ground-station mesh role; null on every other profile.
    pub(crate) role: Option<String>,
    pub(crate) host_kind: &'static str,
    pub(crate) share_on_lan: bool,
    pub(crate) board: Value,
    pub(crate) health: SystemHealth,
    pub(crate) fc_connected: bool,
    #[schemars(with = "String")]
    pub(crate) fc_port: Value,
    pub(crate) sim: bool,
    #[schemars(with = "i64")]
    pub(crate) fc_baud: Value,
    #[serde(rename = "transportOpen")]
    pub(crate) transport_open: bool,
    #[serde(rename = "mavlinkAlive")]
    pub(crate) mavlink_alive: bool,
    #[serde(rename = "heartbeatAgeS")]
    #[schemars(with = "Option<f64>")]
    pub(crate) heartbeat_age_s: Value,
    #[serde(rename = "fcSource")]
    #[schemars(with = "String")]
    pub(crate) fc_source: Value,
    #[serde(rename = "fcLinkHint")]
    #[schemars(with = "String")]
    pub(crate) fc_link_hint: Value,
    #[serde(rename = "fcCommandDownGated")]
    pub(crate) fc_command_down_gated: bool,
    #[serde(rename = "fcVariant")]
    #[schemars(with = "Option<String>")]
    pub(crate) fc_variant: Value,
    #[serde(rename = "fcMspArmed")]
    #[schemars(with = "Option<bool>")]
    pub(crate) fc_msp_armed: Value,
    #[serde(rename = "fcFirmware")]
    #[schemars(with = "String")]
    pub(crate) fc_firmware: Value,
    #[serde(rename = "fcReachable")]
    pub(crate) fc_reachable: bool,
    #[serde(rename = "npuTops")]
    pub(crate) npu_tops: f64,
    #[serde(rename = "hasAccelerator")]
    pub(crate) has_accelerator: bool,
    #[serde(rename = "perceptionTier")]
    pub(crate) perception_tier: &'static str,
    #[serde(rename = "perceptionOffloadTarget")]
    pub(crate) perception_offload_target: Option<String>,
    /// `{binary: found on PATH}` for the video pipeline's external tools.
    pub(crate) dependencies: BTreeMap<String, bool>,
    /// Remote reach: the Tailscale state and HTTPS address, and whether the
    /// Cloudflare tunnel is on.
    pub(crate) remote_access: crate::routes::remote_access::RemoteAccessSummary,
    /// The camera and reconciler sidecar folds.
    #[serde(flatten)]
    pub(crate) extras: Map<String, Value>,
}

/// The host health block `/api/status` and `/api/status/full` carry. An
/// unmeasured field is null, never `0.0`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct SystemHealth {
    pub cpu_percent: Option<f64>,
    pub memory_percent: Option<f64>,
    pub disk_percent: Option<f64>,
    /// The primary thermal zone, degrees C.
    pub temperature: Option<f64>,
    /// Request time, ISO-8601 UTC.
    pub timestamp: String,
}

/// `GET /api/status` → agent status: version, uptime, board, health, the node's
/// profile and mesh role, the FC connection triple, and the dependency map.
///
/// The FC triple + uptime are read from the live state snapshot's runtime extras
/// (the MAVLink service publishes them alongside the vehicle state). The
/// dependency map is a `PATH` scan. `health` is derived from the most-recent
/// hardware snapshots in the logging store; `board` is read from the board
/// sidecar the detector persists. Both degrade in place (health to its
/// zero-valued default, board to `{}`) rather than failing — guaranteed-200,
/// never 500.
pub async fn get_status(State(state): State<AppState>) -> Json<AgentStatus> {
    let snapshot = state.state.snapshot();

    // FC connection triple + uptime from the snapshot extras. Absent snapshot →
    // disconnected with the defaults (port "", baud 0).
    let (fc_connected, fc_port, fc_baud, snapshot_uptime) = fc_from_snapshot(snapshot.as_ref());
    let uptime = snapshot_uptime.unwrap_or_else(|| json!(state.process_uptime_seconds()));

    let dependencies: BTreeMap<String, bool> = VIDEO_DEPENDENCIES
        .iter()
        .map(|name| (name.to_string(), binary_on_path(name)))
        .collect();

    // Health from the store's most-recent hardware snapshots (the collector
    // samples CPU/memory/disk/temperature continuously). On a workstation / macOS
    // host the store's collector is not running, so the snapshot is absent — fall
    // back to a direct host read (`hw_local`) so the health block carries real
    // CPU/memory/disk instead of the zero-valued SystemHealth default. Board from
    // the sidecar the detector persists; when that file is absent (no detector on
    // a workstation host) the board is derived from the host instead of `{}`.
    let signals = ados_control_core::hw_local::hw_signals(&state.logd).await;
    let health = derive_health(signals.as_deref());
    let board = read_board(&state.board_path);
    let board = if board.as_object().map(Map::is_empty).unwrap_or(false) {
        ados_control_core::hw_local::host_board()
    } else {
        board
    };

    // The FC-liveness detail the GCS lane reads (camelCase, like the heartbeat):
    // transportOpen + mavlinkAlive split the truth so a broken-but-open link
    // renders "port open · no MAVLink", heartbeatAgeS validates the link is live,
    // fcSource reflects the picker choice. Present alongside the legacy snake
    // fc_connected (which is now the gated truth, not transport-open).
    let detector = live_detector().await;
    let (npu_tops, has_accelerator, perception_tier, offload_target) =
        perception_fields(&board, detector);

    let liveness = fc_liveness_from_snapshot(snapshot.as_ref());

    // The node's wire-form profile and ground-station mesh role (null on every
    // other profile), resolved exactly as `/api/pairing/info` resolves them, so
    // the two never disagree about what this node is.
    let paths = &state.pairing_paths;
    let (profile, role) = ados_control_core::profile::current_profile_and_role_at(
        &ados_control_core::config::PairingConfig::cached(&paths.config)
            .agent
            .profile,
        &paths.profile_conf,
        &paths.mesh_role,
    );

    // Fold in the camera presence + USB-recovery keys (the same `cameraState` /
    // `cameraUsbRecovery` the cloud heartbeat and the consolidated status carry),
    // present only when their sidecars are fresh + valid. The reconciler
    // verdicts ride the same seam: `managementLink`, `mgmtLinkMode`,
    // `usbRehomeState`, `wifiPowersave`. Both status routes fold them so a GCS
    // on either endpoint sees the same reading.
    let extras: Map<String, Value> =
        crate::routes::status_full::read_camera_status(&state.paths.run_dir)
            .into_iter()
            .chain(crate::routes::status_full::read_reconciler_status(
                &state.paths.run_dir,
            ))
            .collect();

    Json(AgentStatus {
        version: state.agent_version(),
        uptime_seconds: uptime,
        profile,
        role,
        host_kind: ados_protocol::host_kind::read_host_kind().as_str(),
        share_on_lan: ados_control_core::config::host_section(&paths.config).share_on_lan,
        board,
        health,
        fc_connected: fc_connected == json!(true),
        fc_port,
        sim: ados_config::simulation::simulation_enabled(),
        fc_baud,
        transport_open: liveness.transport_open,
        mavlink_alive: liveness.mavlink_alive,
        heartbeat_age_s: liveness.heartbeat_age_s,
        fc_source: liveness.fc_source,
        fc_link_hint: liveness.fc_link_hint,
        fc_command_down_gated: liveness.fc_command_down_gated,
        fc_variant: liveness.fc_variant,
        fc_msp_armed: liveness.fc_msp_armed,
        fc_firmware: liveness.fc_firmware,
        fc_reachable: liveness.fc_reachable,
        npu_tops,
        has_accelerator,
        perception_tier,
        perception_offload_target: offload_target,
        dependencies,
        remote_access: crate::routes::remote_access::remote_access_status(&state),
        extras,
    })
}

/// `GET /api/telemetry` → the vehicle-state dict from the live snapshot, with the
/// four runtime-only extras stripped. An absent snapshot (no state has arrived
/// yet) returns `{}`. While the autopilot takes the system id of its fleet slot,
/// `system_id_note` says how far that is.
pub async fn get_telemetry(State(state): State<AppState>) -> Json<Value> {
    let mut telemetry = project_telemetry(state.state.snapshot());
    if let (Some(fields), Some(note)) = (
        telemetry.as_object_mut(),
        super::fc_identity::recorded_note(&state.paths.run_dir),
    ) {
        fields.insert("system_id_note".into(), note.into());
    }
    Json(telemetry)
}

/// Build the `health` block from merged hardware signals: `{cpu_percent, memory_percent, disk_percent,
/// temperature, timestamp}`.
///
/// `cpu_percent` is the aggregate CPU utilization, `memory_percent` and
/// `disk_percent` are derived used/total ratios (the same arithmetic `psutil`
/// reports), `temperature` is the primary thermal zone. The timestamp is stamped
/// at request time.
///
/// ## An unmeasured field is `null`, never `0.0`
///
/// A `None` signal map (no store AND no local read) — or an individual missing
/// signal — carries that field as an explicit `null`. It used to carry `0.0`,
/// which is a legal reading: 0% CPU is an idle node and 0% disk is an empty one,
/// so a consumer had no way to tell "nothing is reporting" from "everything is
/// fine". `/api/status/full` reported exactly that on every stock node, because
/// the durable store ships off there and nothing fell back to a local read.
///
/// The key is always present and always serializes (an `Option` skipped from the
/// object would put the same ambiguity back one layer up, where a consumer reads
/// a missing key as "not reported" and coerces it). The sibling
/// `diagnostics::collect_system` and `system_resources` blocks already degrade
/// this way.
///
/// Shared with the consolidated `/api/status/full` route, which carries the same
/// `health` block sourced from the same store signals.
pub(crate) fn derive_health(signals: Option<&Map<String, Value>>) -> SystemHealth {
    SystemHealth {
        cpu_percent: signals
            .and_then(|s| signal_num(s, "cpu.util.all"))
            .map(round1),
        memory_percent: signals.and_then(memory_percent).map(round1),
        disk_percent: signals.and_then(disk_percent).map(round1),
        temperature: signals.and_then(|s| signal_num(s, "thermal.primary_c")),
        timestamp: iso8601_utc_now(),
    }
}

#[cfg(test)]
mod tests;
