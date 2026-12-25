//! The `link` sub-block (live radio link, off wfb-stats.json).

use ados_control_core::readings::round2;
use ados_control_core::sidecar::warn_on_version_drift;
use ados_protocol::wfb_status::{mark_stale, LinkState};

use super::*;

/// The reduced live radio link view the `/status` route carries, sourced from
/// `/run/ados/wfb-stats.json`.
///
/// An absent / unparseable / non-object file answers the base: no reading, zero
/// counters, state `connecting`. A snapshot past [`SNAPSHOT_FRESH_S`] answers
/// `stale` with every live reading null.
pub(super) fn link_view(run_dir: &Path) -> Value {
    link_view_from(&wfb_stats_path(run_dir), SystemTime::now())
}

/// The path- and clock-injectable core of [`link_view`].
pub(super) fn link_view_from(path: &Path, now: SystemTime) -> Value {
    let reading = read_fresh_from::<Map<String, Value>>(path, "wfb-stats", now);
    let aged = !reading.is_fresh();
    let mut payload = reading.last_written().unwrap_or_default();
    if !payload.is_empty() {
        warn_on_version_drift(&payload, "wfb-stats");
        if aged {
            mark_stale(&mut payload);
        }
    }

    // A counter the writer has not reported is zero; one a stale snapshot nulled
    // stays null.
    let counter = |key: &str| match payload.get(key) {
        Some(Value::Null) => Value::Null,
        v => json!(v.and_then(json_to_i64).unwrap_or(0)),
    };
    let number = |key: &str| payload.get(key).filter(|v| v.is_number()).cloned();
    let text = |key: &str| {
        payload
            .get(key)
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            .cloned()
    };
    let bitrate_kbps = payload.get("bitrate_kbps").and_then(Value::as_f64);

    json!({
        "rssi_dbm": number("rssi_dbm"),
        "bitrate_mbps": bitrate_kbps.map(|k| round2(k / 1000.0)),
        "bitrate_kbps": bitrate_kbps.map(|k| k as i64),
        "fec_recovered": counter("fec_recovered"),
        // The same reading under its two names.
        "fec_lost": counter("fec_failed"),
        "fec_failed": counter("fec_failed"),
        // The tuned channel, null before the radio has one.
        "channel": number("actual_channel").filter(json_truthy),
        "snr_db": number("snr_db"),
        "noise_dbm": number("noise_dbm"),
        "packets_received": counter("packets_received"),
        "packets_lost": counter("packets_lost"),
        "loss_percent": number("loss_percent"),
        "tx_power_dbm": number("tx_power_dbm"),
        // The radio's declared power path (`host_vbus` / `powered_hub` /
        // `external_5v`), which the panel's brownout warning keys on.
        "topology": text("topology"),
        "state": text("state").unwrap_or_else(|| json!(LinkState::Connecting)),
        // The one-glance link diagnosis + the RX counters that separate the
        // failure modes a bare "0 received" hides.
        "link_diag": text("link_diag"),
        "packets_all": counter("packets_all"),
        "decrypt_errors": counter("decrypt_errors"),
        // The live modulation rung and the ladder's configured cap, so a
        // policy-limited rung is not misread as a bad link. Never a confident 0
        // before the first snapshot: MCS 0 is a real rung.
        "mcs_index": number("mcs_index"),
        "mcs_ladder_cap": number("mcs_ladder_cap"),
    })
}
