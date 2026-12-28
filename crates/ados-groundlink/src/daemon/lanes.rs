//! The application lane and the pilot's socket of the direct role.

use super::direct::Lanes;
use super::*;
use ados_protocol::aux_egress::AuxEgress;

/// The plugin application lane (`radio-aux.sock`, the same socket and
/// protocol the drone's radio service serves) and the drone pilot's socket.
/// The aux consumers hand the lane every decoded AppStream datagram
/// in-process (they already own the decoded ports; nothing binds them twice),
/// and its `send` goes out on the uplink ingress the receive chain's aux
/// transmitter reads. Operator pilot traffic goes to the drone it names, over
/// that drone's hotspot leg or up the aux uplink; the pilot's state comes back
/// over the leg or down through the consumers.
pub(super) async fn unix_lanes(
    config: &WfbConfig,
    aux_counters: &crate::AuxCounters,
    aux_peers: &crate::aux_peers::AuxPeerCache,
    aux_shutdown: &Shutdown,
) -> Lanes {
    let (app_fanout, _) = tokio::sync::broadcast::channel(crate::app_lane::APP_FANOUT_DEPTH);
    let egress = || AuxEgress::uplink(crate::groups::board().ports().clone());
    let app_lane = ados_radio::aux_cmd::AuxCmdState::ground(
        egress(),
        config.aux_tx_port,
        config.aux_enable,
        app_fanout,
    );
    let app_lane_task = {
        let (state, shutdown) = (app_lane.clone(), aux_shutdown.clone());
        tokio::spawn(async move {
            let path = crate::app_lane::socket_path();
            ados_radio::aux_cmd::serve(state, &path, shutdown).await
        })
    };
    let pilot_relay =
        crate::pilot_relay::PilotRelay::new(egress(), aux_peers.clone(), aux_counters.clone());
    tokio::spawn(crate::pilot_relay::follow_fleet(
        pilot_relay.clone(),
        std::path::Path::new(FLEET_REGISTRY_PATH),
        aux_shutdown.clone(),
    ));
    {
        let relay = pilot_relay.clone();
        let shutdown = aux_shutdown.clone();
        tokio::spawn(async move {
            crate::pilot_relay::serve(relay, &crate::pilot_relay::socket_path(), shutdown).await
        });
    }
    (
        Some(Arc::new(app_lane) as Arc<dyn crate::aux_consumer::AppStreamSink>),
        Some(app_lane_task),
        Some(pilot_relay as Arc<dyn crate::aux_consumer::PilotStateSink>),
    )
}
