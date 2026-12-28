//! This node's own radio beside the aggregator: brought up like the direct
//! role's, and forwarded to the aggregator's port over loopback.

use std::net::Ipv4Addr;

use super::*;
use crate::forwarder::{Forwarder, ForwarderState};
use crate::role_radio::RoleRadio;

/// The local forwarder's stderr log.
const LOCAL_FORWARDER_LOG: &str = "wfb-gs-local-forwarder.log";

/// Run the local radio until `shutdown`. With no usable adapter, or while the
/// regulatory gate refuses, the receiver serves relay forwards alone and this
/// retries on a fixed interval, so an adapter plugged in later joins.
pub(super) async fn run(shutdown: Shutdown, state: Arc<Mutex<ReceiverState>>, listen_port: u16) {
    let mut reported = false;
    let radio = loop {
        if let Some(mut radio) = RoleRadio::resolve("receiver", !reported).await {
            {
                // The sidecar names the first local adapter (every one is
                // forwarded) and the adapter left to the mesh carrier, which
                // the mesh manager binds to batman-adv.
                let mut s = state.lock().await;
                s.drone_iface = radio.rx_ifaces()[0].clone();
                s.mesh_adapter = radio.mesh_adapter();
            }
            if radio.prepare(!reported).await {
                break radio;
            }
        }
        if !reported {
            tracing::warn!("wfb_receiver_local_radio_not_ready");
            reported = true;
        }
        tokio::select! {
            _ = shutdown.wait() => return,
            _ = tokio::time::sleep(RESPAWN_INTERVAL) => {}
        }
    };

    // The forwarder with the drone link it captures.
    let mut forwarder: Option<(u32, Forwarder)> = None;
    loop {
        let link = crate::selection::shown_video_link().map(|(_, link)| link);
        if let Some((on, mut running)) = forwarder.take() {
            if running.state(Instant::now()) == ForwarderState::Exited {
                tracing::warn!("wfb_receiver_local_forwarder_exited_respawning");
            } else if Some(on) == link {
                forwarder = Some((on, running));
            } else {
                running.stop().await;
            }
        }
        if forwarder.is_none() {
            if let Some(link_id) = link {
                match Forwarder::start(
                    radio.rx_ifaces(),
                    Ipv4Addr::LOCALHOST,
                    listen_port,
                    link_id,
                    LOCAL_FORWARDER_LOG,
                ) {
                    Ok(started) => forwarder = Some((link_id, started)),
                    Err(e) => {
                        tracing::error!(error = %e, "wfb_receiver_local_forwarder_spawn_failed")
                    }
                }
            }
        }
        let channel = radio.live_channel().await;
        state.lock().await.channel = channel;
        tokio::select! {
            _ = shutdown.wait() => break,
            _ = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }

    if let Some((_, running)) = forwarder {
        running.stop().await;
    }
    state.lock().await.channel = None;
    radio.release().await;
}
