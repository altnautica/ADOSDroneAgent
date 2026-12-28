//! The shape of the swarm bus's published neighbour table, for the services that
//! read or serve it.

use ados_swarm::table::SwarmTable;
use serde_json::Value;

/// The degraded body a consumer serves when the swarm service has published
/// nothing — an absent socket, or a bus that has not opened its radio yet.
///
/// `fleet_id` and `slot` are **null**, not `1` and `0`. Those would be a guess: a
/// reader cannot know the fleet identity of a service that is not running, and
/// reporting the defaults would make an unprovisioned node indistinguishable from a
/// correctly-provisioned fleet-1 node with no neighbours. `slot_conflict`,
/// `swarm_stop`, `radio` and `fleet_key_bound` are null for the same reason: no
/// running bus has looked, whether it can hear, which key it holds or whether the
/// fleet is stopped. The counters are all zero, which is honest — nothing has been
/// transmitted or received. `slots` is an empty array rather than null: an empty
/// registry is an honest description of a node with no registry of its own (every
/// drone, and a ground station that has paired nobody).
pub fn empty_payload() -> Value {
    serde_json::to_value(SwarmTable::default()).expect("a table of plain fields serializes")
}

/// Normalise an arbitrary published value into the contract shape, filling any key
/// the producer omitted.
///
/// The seam that keeps the HTTP surface's contract stable across an agent-version
/// skew: a payload from an older or newer swarm service is served with its own
/// values for the keys it carries and the degraded defaults for the rest, rather
/// than passed through with keys the GCS store requires simply missing.
pub fn normalise_payload(published: Option<&Value>) -> Value {
    let mut out = empty_payload();
    let Some(Value::Object(src)) = published else {
        return out;
    };
    for key in PAYLOAD_KEYS {
        match src.get(key) {
            // A counter block from a producer that predates a counter still
            // answers for every key the contract names.
            Some(Value::Object(counters)) if key == "counters" => {
                for (k, v) in counters {
                    out[key][k] = v.clone();
                }
            }
            Some(v) => out[key] = v.clone(),
            None => {}
        }
    }
    out
}

/// The top-level keys of the published payload. `slot_conflict` is `true` while a
/// peer is beaconing this node's own slot, `false` when none is, and `null` when
/// no running bus has reported.
pub const PAYLOAD_KEYS: [&str; 12] = [
    "fleet_id",
    "slot",
    "sender_id",
    "slot_conflict",
    "fleet_key_bound",
    "swarm_stop",
    "directive",
    "own",
    "neighbors",
    "counters",
    "slots",
    "radio",
];

/// The keys the contract requires on a neighbour row. Exported so the shape is
/// asserted from one list rather than a hand-copied one per test.
pub const NEIGHBOR_KEYS: [&str; 26] = [
    "slot",
    "device_id",
    "seq_ms",
    "lat",
    "lon",
    "alt_msl_m",
    "vx_ms",
    "vy_ms",
    "vz_ms",
    "heading_deg",
    "armed",
    "airborne",
    "guided",
    "emergency",
    "gps_ok",
    "full_video",
    "mode_precedence",
    "behaviour",
    "table_hash",
    "stop_latched",
    "stop_epoch",
    "return_alt_m",
    "ghost",
    "age_ms",
    "rssi_dbm",
    "sender_id",
];

/// The keys the contract requires in the counter block.
pub const COUNTER_KEYS: [&str; 9] = [
    "beacons_tx",
    "beacons_rx",
    "beacons_bad_magic",
    "beacons_bad_tag",
    "beacons_replayed",
    "beacons_slot_conflict",
    "beacons_stale_dropped",
    "neighbors_now",
    "ghosts_now",
];

/// The keys the contract requires on a slot-table row. Exported so the shape is
/// asserted from one list rather than a hand-copied one per test, same as
/// [`NEIGHBOR_KEYS`] and [`COUNTER_KEYS`].
pub const SLOT_KEYS: [&str; 3] = ["slot", "device_id", "return_alt_m"];
