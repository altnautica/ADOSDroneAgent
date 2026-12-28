//! The fleet reconcilers a ground station runs for the life of the front. Each
//! is idle (no radio traffic) once the fleet agrees with the registry.

use std::path::PathBuf;
use std::sync::Arc;

use ados_control_core::state::AppState;
use ados_protocol::aux_egress::AuxEgress;
use ados_protocol::aux_rpc_proxy::AuxRpcProxy;

use crate::routes::{
    gs_fleet_bearer, gs_fleet_detections, gs_fleet_enroll, gs_fleet_members, gs_fleet_slot,
    gs_radio_group,
};

/// Spawn the slot and enrolment reconcilers over the ground station's
/// relay-proxy caller `proxy`.
pub fn spawn_fleet_reconcilers(proxy: &Arc<AuxRpcProxy>, config_path: PathBuf) {
    // Fleet address delivery: the ground station allocates a slot at pair
    // time and tells the drone its fleet address over the aux uplink.
    // Reachable even when the drone holds the wrong slot, because the uplink
    // is addressed on the ground station's link id rather than the drone's;
    // and, through the provisional uplink (the default fleet's ground link
    // id, which the receive unit transmits on when this ground is on another
    // fleet), even when it is still on the default fleet an auto-pair bind
    // leaves it on. That proxy shares this one's pending calls, so the
    // proxy's response listener answers it too.
    let provisional = Arc::new(proxy.over_egress(AuxEgress::direct(
        ados_link_model::config::PROVISIONAL_UPLINK_PORT,
    )));
    tokio::spawn(gs_fleet_slot::run_slot_reconciler(
        gs_fleet_slot::Uplinks {
            fleet: Arc::clone(proxy),
            provisional: Some(provisional),
        },
        config_path,
    ));
    // Fleet enrolment: registers each drone the ground station can hear, so
    // an unattended auto-bind (which has no device id to allocate against at
    // bind time) still gets a slot and the per-pair relay secret the
    // reconcilers above key on.
    tokio::spawn(gs_fleet_enroll::run_enroll_reconciler());
}

/// Spawn the pass that keeps the fleet document current, the choice of each
/// drone's link, the end of its moves between radio groups, the removed drones
/// that have not confirmed and the detections fan-in, which asks nothing of any
/// drone until somebody listens.
pub fn spawn_fleet_view(state: &AppState) {
    let control = gs_fleet_members::fleet_control();
    tokio::spawn(gs_fleet_members::task::run(
        state.clone(),
        Arc::clone(&control),
    ));
    tokio::spawn(gs_fleet_bearer::run(state.clone(), Arc::clone(&control)));
    tokio::spawn(gs_radio_group::settle_arrivals());
    tokio::spawn(gs_fleet_members::removal::follow_up(state.clone()));
    tokio::spawn(gs_fleet_detections::upstream::run(state.clone(), control));
}
