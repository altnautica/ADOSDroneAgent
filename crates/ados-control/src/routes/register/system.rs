//! Node identity, health, FC reads, services, fleet, signing and the composite
//! status and diagnostics reads.

use crate::front::FrontState;
use crate::routes::{
    battery, can, dashboard, diag_storage, diagnostics, fleet, mavlink_ports, relay_secret,
    services, signing, signing_write, status, status_full, swarm, system, system_resources,
};
use ados_control_core::routes::table::Routes;
use ados_control_core::routes::ws_ticket;
use ados_control_core::service_control;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    r.get_typed("/healthz", system::healthz)
        .get_typed("/api/version", system::get_version)
        .get_typed("/api/status", status::get_status)
        .get_typed("/api/telemetry", status::get_telemetry)
        .get_typed("/api/time", system::get_time)
        // Control-plane RTT echo: a cheap FC-independent `{pong: epoch_ms}` the
        // GCS times its round-trip around. Public (no key), never touches the FC.
        .get_typed("/api/ping", system::get_ping)
        // FC-source picker enumeration: the serial devices an FC could be on (a
        // filesystem scan, never a probe).
        .get_typed("/api/mavlink/ports", mavlink_ports::list_ports)
        // CAN passthrough: a deliberate 501 (no agent-side bridge). The GCS
        // probes it and falls back to the MAVLink CAN_FORWARD path.
        .post_typed("/api/can/passthrough", can::can_passthrough)
        // The `ados-*.service` inventory, the allowlisted per-unit restart and
        // the supervisor restart that cycles the whole agent process tree.
        .get_typed("/api/services", services::list_services)
        .post_typed(
            "/api/services/{name}/restart",
            service_control::restart_service,
        )
        .post_typed(
            "/api/v1/system/restart-supervisor",
            service_control::restart_supervisor,
        )
        // Fleet roster and the relay peer secret.
        .get_typed("/api/relay/peer-secret", relay_secret::get_peer_secret)
        .post_typed("/api/relay/peer-secret", relay_secret::post_peer_secret)
        .get_typed("/api/fleet/enrollment", fleet::get_enrollment)
        // MAVLink v2 signing: FC capability, counters, and the enroll/disable
        // writes that push a key to the FC and clear its store.
        .get_typed("/api/mavlink/signing/capability", signing::capability)
        .get_typed("/api/mavlink/signing/counters", signing::counters)
        .post_typed("/api/mavlink/signing/enroll-fc", signing_write::enroll_fc)
        .post_typed(
            "/api/mavlink/signing/disable-on-fc",
            signing_write::disable_on_fc,
        )
        // WebSocket auth ticket mint: exchanges the pairing key for a
        // short-lived HMAC ticket a browser hands to a WebSocket handshake.
        .post_typed("/api/_ws/ticket", ws_ticket::mint_ws_ticket)
        // The consolidated status and the agent webapp's one-pager poll.
        .get_typed("/api/status/full", status_full::get_full_status)
        .get_typed(
            "/api/v1/dashboard/snapshot",
            dashboard::get_dashboard_snapshot,
        )
        // The swarm neighbour table. Profile-agnostic: a drone answers it with
        // the ground station powered off.
        .get_typed("/api/swarm/neighbors", swarm::get_neighbors)
        // The fleet stop, its release and the fleet directive, issued from any
        // node to every other one over the swarm bus.
        .post_typed("/api/swarm/stop", swarm::post_stop)
        .post_typed("/api/swarm/resume", swarm::post_resume)
        .post_typed("/api/swarm/directive", swarm::post_directive)
        // Per-pack battery health.
        .get_typed("/api/v1/battery", battery::get_battery)
        // System resources, the composite triage snapshot, the per-hop video
        // verifier and the storage-wear verdict.
        .get_typed("/api/system", system_resources::get_system_resources)
        .get_typed("/api/v1/diagnostics", diagnostics::get_diagnostics)
        .get_typed("/api/diag/video", diagnostics::get_video_diagnostics)
        .get_typed("/api/diag/storage", diag_storage::get_storage_diagnostics)
}
