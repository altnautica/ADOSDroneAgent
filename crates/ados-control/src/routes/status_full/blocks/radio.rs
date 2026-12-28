//! WFB status view: the same store-first / sidecar-fallback read /api/wfb uses.

use ados_control_core::state::AppState;
use ados_control_core::wfb_pair_state::{self, PairStatus};
use ados_protocol::paths;
use serde_json::Map;
use serde_json::Value;

/// The WFB-ng link status the video gate + the radio block both read.
///
/// This daemon has no in-process WFB manager, so the status is read the same way
/// `/api/wfb` does: a fresh store row (the radio ships its full status body to
/// the durable store as a `link.wfb_status` event each heartbeat), else the
/// `/run/ados/wfb-stats.json` sidecar ([`crate::routes::wfb::choose_wfb_status`]).
/// Returns the finalized `/api/wfb` body as a map, with this node's pair identity
/// where the writer reports none, or `None` when no source has a usable body.
pub(crate) async fn wfb_status_view(state: &AppState) -> Option<Map<String, Value>> {
    let cfg = ados_config::wfb_status::load(&state.pairing_paths.config).unwrap_or_default();
    let store = latest_wfb_status(state).await;
    match crate::routes::wfb::choose_wfb_status(
        store,
        &cfg,
        &state.paths.run_dir.join(paths::WFB_STATS_JSON),
        ados_protocol::wfb_status::now_unix_micros(),
    ) {
        Value::Object(mut map) if !map.is_empty() => {
            if !map.contains_key("paired") {
                let paths = &state.pairing_paths;
                let role = wfb_pair_state::bind_role(paths);
                let pair = wfb_pair_state::status(&paths.config, &paths.wfb_key_dir, role);
                insert_pair_identity(&mut map, &pair);
            }
            Some(map)
        }
        _ => None,
    }
}

/// Add the pair identity a drone's sidecar carries and a ground station's does
/// not, so a paired ground station never reads as unpaired.
pub(crate) fn insert_pair_identity(status: &mut Map<String, Value>, pair: &PairStatus) {
    for (key, value) in [
        ("paired", Value::Bool(pair.paired)),
        ("paired_with_device_id", pair.peer.clone()),
        ("paired_at", pair.paired_at.clone()),
        (
            "public_key_fingerprint",
            if pair.paired {
                pair.fingerprint.clone()
            } else {
                Value::Null
            },
        ),
        ("auto_pair_enabled", Value::Bool(pair.auto_pair_enabled)),
    ] {
        status.insert(key.to_string(), value);
    }
}

/// The most-recent full wfb-status snapshot + its emit timestamp, or `None` when the
/// store is unreachable / holds no such event / the detail is empty.
pub(crate) async fn latest_wfb_status(state: &AppState) -> Option<(Map<String, Value>, i64)> {
    let rows = state
        .logd
        .rows("events", 1, Some("link.wfb_status"))
        .await?;
    let row = rows.first()?.as_object()?;
    let detail = row.get("detail")?.as_object()?;
    if detail.is_empty() {
        return None;
    }
    let ts_us = row
        .get("ts_us")
        .and_then(Value::as_f64)
        .map(|v| v as i64)
        .unwrap_or(0);
    Some((detail.clone(), ts_us))
}
