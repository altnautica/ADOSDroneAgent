//! What a status view says once its writer stopped updating it.

use serde_json::{Map, Value};

use super::LinkState;

/// The keys that describe the link at the moment the writer sampled it. The
/// rest of a status body (identity, channel, configured power, kill counters)
/// stays true after the writer stops.
const LIVE_KEYS: &[&str] = &[
    "acquire_state",
    "age_ms",
    "bitrate_kbps",
    "bitrate_mbps",
    "channel_locked",
    "decrypt_errors",
    "diversity",
    "encoder_bitrate_kbps",
    "fec_failed",
    "fec_k",
    "fec_n",
    "fec_recovered",
    "hop_state",
    "link_diag",
    "loss_percent",
    "mcs_index",
    "measured_loss_percent",
    "noise_dbm",
    "packets_all",
    "packets_bad",
    "packets_lost",
    "packets_received",
    "peer_widths",
    "phy_muted",
    "recommended_bitrate_kbps",
    "recommended_tier_idx",
    "recommended_tier_name",
    "rf_unverified",
    "rssi_dbm",
    "rssi_max",
    "rssi_min",
    "rx_silent_seconds",
    "sample_source",
    "session_packets",
    "snr_db",
    "tx_bytes_per_s",
    "tx_power_readback_dbm",
    "tx_video_recvq_bytes",
    "tx_video_stalled",
    "valid_rx_packets_per_s",
    "video_inbound_bytes_per_s",
    "width_mhz",
];

/// Turn `status` into the view of a writer that stopped: the state becomes
/// [`LinkState::Stale`] and every live reading becomes null, so a last-known
/// number can never read as the link's condition now.
pub fn mark_stale(status: &mut Map<String, Value>) {
    for key in LIVE_KEYS {
        if let Some(v) = status.get_mut(*key) {
            *v = Value::Null;
        }
    }
    if let Some(v) = status.get_mut("adapters") {
        *v = Value::Array(Vec::new());
    }
    let stale = Value::from(LinkState::Stale.as_str());
    if let Some(v) = status.get_mut("link_state") {
        *v = stale.clone();
    }
    status.insert("state".to_string(), stale);
}
