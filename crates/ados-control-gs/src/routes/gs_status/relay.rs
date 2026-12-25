//! The `mesh` sub-block + the relay/receiver routes (store-first, sidecar-fallback).

use super::*;

/// The `/status` `mesh` sub-block from the store's `mesh.state` event, projecting
/// the fields the live route reads off `mesh-state.json` (`up`, `peer_count`
/// = neighbor count, `selected_gateway`, `partition`, `mesh_id`, `carrier`). `None` when the
/// store is unreachable, holds no such event, or holds only a stale one, so the
/// caller falls back to the sidecar.
pub(super) async fn latest_status_mesh_block(state: &AppState) -> Option<MeshBlock> {
    let detail = latest_event_detail(state, "mesh.state").await?;
    Some(mesh_block_from_snapshot(&detail))
}

/// The `/status` mesh block. Every reading is `null` under `stale: true` when
/// no current snapshot exists.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct MeshBlock {
    /// The carrier the snapshot names (`raw` on the raw-injection carrier),
    /// passed through.
    pub carrier: Value,
    /// The mesh id the snapshot names, passed through.
    pub mesh_id: Value,
    pub partition: Option<bool>,
    /// The neighbour count.
    pub peer_count: Option<usize>,
    /// The selected gateway the snapshot names, passed through.
    pub selected_gateway: Value,
    pub stale: bool,
    pub up: Option<bool>,
}

/// Project the `/status` `mesh` block from a FRESH mesh snapshot body (the stored
/// event detail or the sidecar). Flags are truthiness-coerced and lists reduced to
/// their length, and the block carries `stale: false` so a client always reads the
/// verdict off the same key instead of inferring it from a key's absence.
pub(super) fn mesh_block_from_snapshot(snap: &Map<String, Value>) -> MeshBlock {
    let peer_count = snap
        .get("neighbors")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
    MeshBlock {
        carrier: snap.get("carrier").cloned().unwrap_or(Value::Null),
        mesh_id: snap.get("mesh_id").cloned().unwrap_or(Value::Null),
        partition: Some(snap.get("partition").is_some_and(json_truthy)),
        peer_count: Some(peer_count),
        selected_gateway: snap.get("selected_gateway").cloned().unwrap_or(Value::Null),
        stale: false,
        up: Some(snap.get("up").is_some_and(json_truthy)),
    }
}

/// The `mesh` block when no current snapshot exists: the same keys, every
/// value `null`, `stale: true`.
///
/// The keys stay so a consumer reading `up` gets `null` (unknown) rather than
/// finding the key gone and coercing it — and `up: false` is NOT used, because
/// "the mesh is down" is a measurement this node cannot make when nothing is
/// reporting.
pub(super) fn mesh_block_stale() -> MeshBlock {
    MeshBlock {
        carrier: Value::Null,
        mesh_id: Value::Null,
        partition: None,
        peer_count: None,
        selected_gateway: Value::Null,
        stale: true,
        up: None,
    }
}

/// The `/status` `mesh` block from the `mesh-state.json` sidecar, projecting the
/// same fields. An absent / unparseable / non-object / **stale** file yields
/// the `stale: true` block: the mesh poll loop rewrites this file each tick, so a
/// file older than the freshness window is the last thing a dead loop wrote, and
/// it used to be served verbatim as the current mesh state.
pub(super) fn mesh_block_from_sidecar(path: &Path, now: SystemTime) -> MeshBlock {
    let Some(snap) = read_fresh_json(path, "mesh-state", now) else {
        return mesh_block_stale();
    };
    // Best-effort schema-drift signal (never reject): warn when the mesh-state
    // sidecar was written by an agent with a different schema version, then read
    // anyway. The writer const lives in the groundlink crate, so compare against
    // the shared registry.
    let got = snap.get("version").and_then(Value::as_u64).unwrap_or(0) as u16;
    if let Some(ours) = ados_protocol::contracts::sidecar_version("mesh-state") {
        ados_protocol::sidecar::check_sidecar_version("mesh-state", got, ours);
    }
    mesh_block_from_snapshot(&snap)
}

/// A snapshot body served as live, stamped `stale: false`.
pub(super) fn fresh_snapshot_body(mut detail: Map<String, Value>) -> Map<String, Value> {
    detail.insert("stale".to_string(), Value::Bool(false));
    detail
}

/// The reply for a relay/receiver counter route with no current snapshot: every
/// key the last known snapshot carried, nulled, plus `stale: true`.
///
/// Nulling the stale snapshot's own keys rather than emitting a bare
/// `{"stale": true}` keeps the key set a client already reads intact — a key that
/// vanishes reads as "not reported" and gets coerced to 0 or false downstream,
/// which is the same failure in a different costume. With no snapshot at all the
/// key set is genuinely unknown, so the body is just the marker.
fn stale_snapshot_body(last_known: Map<String, Value>) -> Map<String, Value> {
    let mut out: Map<String, Value> = last_known
        .into_iter()
        .map(|(k, _v)| (k, Value::Null))
        .collect();
    out.insert("stale".to_string(), Value::Bool(true));
    out
}

/// The relay loop's sidecar as the route serves it: its counters while the loop
/// rewrites it, else the nulled stale shape with the keys it last wrote.
pub(super) fn relay_snapshot_body(reading: Reading<Map<String, Value>>) -> Map<String, Value> {
    match reading {
        Reading::Fresh(snap) if !snap.is_empty() => fresh_snapshot_body(snap),
        other => stale_snapshot_body(other.last_written().unwrap_or_default()),
    }
}

/// `GET /api/v1/ground-station/wfb/relay/status` → relay-side fragment counters.
///
/// `404` `E_WRONG_ROLE` off a relay node. On a relay, reads the store's
/// most-recent `gs.relay_state` event (the relay loop ships the same body it
/// writes to the sidecar), falling back to the `/run/ados/wfb-relay.json`
/// sidecar. Both reads are age-gated to `SNAPSHOT_FRESH_S`; with neither
/// current the body is the nulled `stale: true` shape, never the counters a dead
/// relay loop last wrote.
///
/// The relay loop owns the counter keys; they pass through.
pub async fn get_wfb_relay_status(
    State(state): State<AppState>,
) -> crate::routes::wire::Reply<Map<String, Value>> {
    let role = ground_station_role(&state);
    if role != "relay" {
        return Err(wrong_role("relay"));
    }
    if let Some(detail) = latest_event_detail(&state, "gs.relay_state").await {
        return Ok(Json(fresh_snapshot_body(detail)));
    }
    let path = wfb_relay_path(&state.paths.run_dir);
    let reading = read_fresh_from(&path, "wfb-relay", SystemTime::now());
    Ok(Json(relay_snapshot_body(reading)))
}

/// `GET /wfb/receiver/relays`: the receiver loop's per-relay records, passed
/// through; `null` under `stale: true` when nothing is current.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ReceiverRelays {
    pub relays: Value,
    pub stale: bool,
}

/// `GET /wfb/receiver/combined`: the combined FEC output counters as the
/// receiver loop wrote them, every one `null` under `stale: true` when nothing
/// is current.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct ReceiverCombined {
    pub fec_repaired: Value,
    pub fragments_after_dedup: Value,
    pub output_kbps: Value,
    pub stale: bool,
    pub up: Value,
}

/// `GET /api/v1/ground-station/wfb/receiver/relays` → per-relay fragment counters.
///
/// `404` `E_WRONG_ROLE` off a receiver node. On a receiver, reads the store's
/// most-recent `gs.receiver_state` event projected to `{relays}`, falling back to
/// the `/run/ados/wfb-receiver.json` sidecar. Both age-gated; with neither
/// current, `relays` is `null` under `stale: true` — NOT the empty list, which
/// reads as "looked, found no relays".
pub async fn get_wfb_receiver_relays(
    State(state): State<AppState>,
) -> crate::routes::wire::Reply<ReceiverRelays> {
    let role = ground_station_role(&state);
    if role != "receiver" {
        return Err(wrong_role("receiver"));
    }
    if let Some(detail) = latest_event_detail(&state, "gs.receiver_state").await {
        return Ok(Json(slice_receiver_relays(&detail)));
    }
    Ok(Json(
        match read_fresh_json(
            &wfb_receiver_path(&state.paths.run_dir),
            "wfb-receiver",
            SystemTime::now(),
        ) {
            Some(snap) => slice_receiver_relays(&snap),
            None => ReceiverRelays {
                relays: Value::Null,
                stale: true,
            },
        },
    ))
}

/// `GET /api/v1/ground-station/wfb/receiver/combined` → combined FEC output stats.
///
/// `404` `E_WRONG_ROLE` off a receiver node. On a receiver, reads the store's
/// `gs.receiver_state` event projected to `{fragments_after_dedup, fec_repaired,
/// output_kbps, up}`, falling back to the `/run/ados/wfb-receiver.json` sidecar
/// (same projection + per-key defaults). Both age-gated; with neither current
/// every counter is `null` under `stale: true`, because a zeroed counter and a
/// `up: false` are readings this node cannot make when nothing is reporting.
pub async fn get_wfb_receiver_combined(
    State(state): State<AppState>,
) -> crate::routes::wire::Reply<ReceiverCombined> {
    let role = ground_station_role(&state);
    if role != "receiver" {
        return Err(wrong_role("receiver"));
    }
    if let Some(detail) = latest_event_detail(&state, "gs.receiver_state").await {
        return Ok(Json(slice_receiver_combined(&detail)));
    }
    Ok(Json(
        match read_fresh_json(
            &wfb_receiver_path(&state.paths.run_dir),
            "wfb-receiver",
            SystemTime::now(),
        ) {
            Some(snap) => slice_receiver_combined(&snap),
            None => receiver_combined_stale(),
        },
    ))
}

/// Project the `/wfb/receiver/relays` shape from a FRESH receiver-state body:
/// `{relays}` (the key defaulting to the empty list when the snapshot itself
/// omits it — that IS a current reading of "no relays") plus `stale: false`.
pub(super) fn slice_receiver_relays(detail: &Map<String, Value>) -> ReceiverRelays {
    ReceiverRelays {
        relays: detail.get("relays").cloned().unwrap_or_else(|| json!([])),
        stale: false,
    }
}

/// Project the `/wfb/receiver/combined` shape from a FRESH receiver-state body,
/// applying the same per-key defaults the live route applies so an omitted key
/// coalesces identically whether it is absent from the stored detail or the
/// sidecar.
pub(super) fn slice_receiver_combined(detail: &Map<String, Value>) -> ReceiverCombined {
    let counter = |key: &str| detail.get(key).cloned().unwrap_or_else(|| json!(0));
    ReceiverCombined {
        fec_repaired: counter("fec_repaired"),
        fragments_after_dedup: counter("fragments_after_dedup"),
        output_kbps: counter("output_kbps"),
        stale: false,
        up: detail.get("up").cloned().unwrap_or(Value::Bool(false)),
    }
}

/// The `/wfb/receiver/combined` shape with nothing current: the same four keys,
/// nulled, under `stale: true`.
pub(super) fn receiver_combined_stale() -> ReceiverCombined {
    ReceiverCombined {
        fec_repaired: Value::Null,
        fragments_after_dedup: Value::Null,
        output_kbps: Value::Null,
        stale: true,
        up: Value::Null,
    }
}

// ---------------------------------------------------------------------------
// GET /api/v1/ground-station/wfb — the live radio channel and TX power.
// ---------------------------------------------------------------------------

/// `GET /api/v1/ground-station/wfb` → `{channel, tx_power_dbm, backend,
/// radiod_version}` read from the live radio sidecar (`wfb-stats.json`): the
/// channel the radio is actually tuned to, its effective TX power, and the
/// radio path driving it. Each is `null` when the sidecar is absent, older
/// than `SNAPSHOT_FRESH_S`, or does not carry it — never a configured default
/// dressed up as a reading. `404` `E_PROFILE_MISMATCH` off a ground-station
/// node.
pub async fn get_wfb(State(state): State<AppState>) -> Json<GsWfbView> {
    Json(wfb_view_from(
        &wfb_stats_path(&state.paths.run_dir),
        SystemTime::now(),
    ))
}

/// `GET /wfb`: the channel the radio is tuned to, its effective TX power and
/// the radio path, each `null` when the radio is not reporting it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct GsWfbView {
    pub channel: Option<i64>,
    pub tx_power_dbm: Option<serde_json::Number>,
    /// `kernel` (monitor mode) or `userspace` (the radio driver daemon).
    pub backend: Option<String>,
    /// The radio driver daemon's version, when it drives the radio.
    pub radiod_version: Option<String>,
}

/// The path-injectable core of [`get_wfb`].
pub(super) fn wfb_view_from(path: &Path, now: SystemTime) -> GsWfbView {
    let live = read_fresh_json(path, "wfb-stats", now).unwrap_or_default();
    let channel = live
        .get("actual_channel")
        .and_then(json_to_i64)
        .filter(|&c| c > 0);
    let tx_power_dbm = match live.get("tx_power_dbm") {
        Some(Value::Number(n)) => Some(n.clone()),
        _ => None,
    };
    let text = |key: &str| live.get(key).and_then(Value::as_str).map(str::to_owned);
    GsWfbView {
        channel,
        tx_power_dbm,
        backend: text("backend"),
        radiod_version: text("radiod_version"),
    }
}
