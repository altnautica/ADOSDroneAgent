//! The ground's RadioCaps loop: advertise this station's radio on the uplink
//! control plane, echo the drone's data-plane width switch and retune the
//! receive adapters to the width both ends agreed. Silent on a radio that does
//! not advertise (the kernel path) and while no pair key reads cleanly.

use ados_link_model::hop::caps::{
    build_radio_caps, is_narrowband, slot_clock_us_at, RadioCaps, CAPS_INTERVAL,
};
use ados_link_model::hop::width_switch::WidthFollower;

use super::*;
use crate::wfb_rx::GroundRadio;

/// Retry cadence for binding the send socket. Fixed and uncapped.
const BIND_RETRY: Duration = Duration::from_secs(5);

/// Run for the service's lifetime. `base_width_mhz` is the configured data
/// width: a narrowband width is fixed by the firmware both ends loaded, so
/// the handshake is not followed then. Keyed hopping is advertised while the
/// hopper runs ([`keyed_follow_loop`]).
pub async fn caps_follow_loop(
    cache: GsPresenceCache,
    radio: Arc<dyn GroundRadio>,
    base_width_mhz: u8,
) {
    let sock = loop {
        match UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).await {
            Ok(s) => break s,
            Err(e) => {
                tracing::warn!(error = %e, "ground_caps_bind_failed; retrying");
                tokio::time::sleep(BIND_RETRY).await;
            }
        }
    };
    let target = (std::net::Ipv4Addr::LOCALHOST, PRESENCE_EMIT_PORT);
    let narrow = is_narrowband(base_width_mhz);
    let mut follower = WidthFollower::default();
    loop {
        let wait = match (radio.local_caps(), resolve_pair_key().0) {
            (Some(local), Some(key)) => {
                let now = std::time::Instant::now();
                let exchange = cache.caps();
                let peer = exchange.peer_fresh(now);
                if !narrow {
                    if let Some(width) = follower.step(now, &local, peer.as_ref()) {
                        radio.set_data_width(width).await;
                    }
                }
                let clock = slot_clock_us_at(now);
                let mut advert =
                    follower.advert(RadioCaps::advertise(&local, exchange.own_hash(), clock));
                advert.flags |= exchange.keyed_flags(now);
                if let Err(e) = sock.send_to(&build_radio_caps(&advert, &key), target).await {
                    tracing::debug!(error = %e, "ground_caps_send_failed");
                }
                if let Some(offset) = exchange.peer_clock_offset_us(now) {
                    follower.sent(now, (clock as i64 + offset).max(0) as u64);
                }
                follower
                    .wait(std::time::Instant::now())
                    .min(exchange.advert_interval())
            }
            _ => CAPS_INTERVAL,
        };
        tokio::time::sleep(wait).await;
    }
}
