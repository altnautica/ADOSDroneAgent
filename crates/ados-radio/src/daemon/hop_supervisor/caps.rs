//! The drone's RadioCaps loop: advertise this radio's capabilities on the
//! control plane, lead the data-plane width handshake and keep the data plane
//! on the PHY both ends advertise. Silent on a backend that does not advertise
//! (the kernel path).

use super::*;
use crate::backend::{LivePlanes, RadioBackend};
use crate::hop::caps::{
    build_radio_caps, is_narrowband, negotiate, slot_clock_us_at, CapsExchange, LinkPhy, RadioCaps,
    BASELINE_WIDTH_MHZ, CAPS_INTERVAL, FLAG_KEYED_HOP,
};
use crate::hop::width_switch::WidthLeader;

/// Bind the control plane and run [`caps_leader_on`]. Ends at once when the
/// send socket cannot be bound.
pub(crate) async fn run_caps_leader(
    iface: &str,
    backend: DynBackend,
    want_width: u8,
    keyed: bool,
    pair_key: &[u8; 32],
    exchange: Arc<CapsExchange>,
    cancel: Shutdown,
) {
    let Ok(control) = LoopbackControl::bind(iface, backend.clone()).await else {
        return;
    };
    caps_leader_on(
        &control, &*backend, want_width, keyed, pair_key, &exchange, cancel,
    )
    .await;
}

/// The loop over `control`. `want_width` is the configured data width: 40
/// MHz is led through the handshake, a narrowband width is fixed by the
/// firmware both ends loaded. `keyed` advertises keyed hopping.
pub async fn caps_leader_on<C: ControlPlane>(
    control: &C,
    backend: &(dyn RadioBackend<Planes = LivePlanes> + Send + Sync),
    want_width: u8,
    keyed: bool,
    pair_key: &[u8; 32],
    exchange: &CapsExchange,
    cancel: Shutdown,
) {
    let narrow = is_narrowband(want_width);
    let mut leader = WidthLeader::new(if narrow {
        BASELINE_WIDTH_MHZ
    } else {
        want_width
    });
    let mut applied: Option<LinkPhy> = None;
    loop {
        let wait = match backend.local_caps().await {
            None => {
                applied = None;
                CAPS_INTERVAL
            }
            Some(local) => {
                let now = Instant::now();
                let clock = slot_clock_us_at(now);
                let peer = exchange.peer_fresh(now);
                let width = if narrow {
                    want_width
                } else {
                    leader.step(now, clock, &local, peer.as_ref());
                    leader.active()
                };
                let mut phy = negotiate(&local, peer.as_ref(), width);
                if narrow {
                    phy.width_mhz = want_width;
                }
                if applied != Some(phy) && backend.apply_link_phy(phy).await {
                    applied = Some(phy);
                }
                let mut advert =
                    leader.advert(RadioCaps::advertise(&local, exchange.own_hash(), clock));
                if keyed {
                    advert.flags |= FLAG_KEYED_HOP;
                }
                control
                    .send_control(&build_radio_caps(&advert, pair_key))
                    .await;
                leader.interval()
            }
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = cancel.wait() => return,
        }
    }
}
