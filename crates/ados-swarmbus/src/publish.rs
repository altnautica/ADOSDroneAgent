//! The neighbour-table payload published on `/run/ados/swarm.sock`.
//!
//! One JSON object per publish, newline-terminated, on every beacon received and
//! at least at the beacon rate. The record is [`ados_swarm::table::SwarmTable`],
//! which the onboard control loop reads back; `ados-control` serves the same
//! bytes on `GET /api/swarm/neighbors`, and Mission Control's beacon store is
//! typed against exactly this shape. That makes it a **published contract**: the
//! tests below pin every key name and every null rule, because a rename here is a
//! silent break in the operator's fleet view.
//!
//! Two rules the shape follows throughout:
//!
//! - **A missing reading is `null`, never a plausible number.** `rssi_dbm` is null
//!   when the capture carried no signal field and `device_id` is null when the
//!   slot cannot be joined to an identity. A beacon with its `gps_ok` bit clear
//!   carries a placeholder fix (0°, 0°, zero velocity), so its position,
//!   altitude, velocity and heading are null: a map would otherwise plot the
//!   drone at 0°N 0°E. A fabricated `-100 dBm` or an empty string would render as
//!   a real value.
//! - **Derived fields are computed here, not on the client.** `heading_deg` and
//!   `age_ms` are emitted so every consumer agrees on them; two clients deriving
//!   heading with different argument orders would mirror the map.
//! - **`sender_id` is the bus identity of one sender run**: the 16-hex nonce
//!   prefix its beacons are sealed under. Two senders provisioned into one slot
//!   carry different ids, and the separation layer breaks their tie on them. The
//!   top-level `sender_id` is this node's own, `null` until its radio has opened.
//! - **`neighbors` is who is heard; `slots` is who is registered.** The
//!   `neighbors` array holds only slots this node's radio has actually received a
//!   beacon from since it started; `slots` holds the fleet's whole registered-slot
//!   table (slot → device id) regardless of whether that slot is currently
//!   beaconing. The two differ exactly when a drone is lost, which is the
//!   operator-facing fact `slots` exists to carry — a slot present in `slots` but
//!   absent from `neighbors` is a drone the fleet issued a slot to and has since
//!   stopped hearing.
//! - **A `ghost` is an aircraft that was flying when it was last heard.** Its row
//!   stays, `age_ms` rising, so everybody keeps clear of where it may be. It is
//!   not somebody heard: `neighbors_now` leaves it out and `ghosts_now` counts it.
//! - **`radio` says whether the bus can hear at all.** `{open, iface}` is set by
//!   the radio supervisor. A bus whose radio never opened publishes the same
//!   empty table and zeroed counters as a healthy listener with nobody in range;
//!   `open: false` is what tells the two apart.
//! - **`fleet_key_bound` says whether the table can be trusted to steer on.**
//!   `true` when frames are authenticated under the fleet's bound key; `false`
//!   on a node still running the cold-start key, which anyone can derive from the
//!   public source and so forge beacons under. The onboard control laws refuse a
//!   table that is not bound; the operator view still shows it.

use std::collections::BTreeMap;
use std::time::Instant;

use ados_swarm::table::{
    SwarmDirective, SwarmNeighbor, SwarmRadio, SwarmSlot, SwarmStop, SwarmTable, SwarmTableCounters,
};
use serde_json::Value;

use crate::crypto::NONCE_PREFIX_LEN;
use crate::neighbors::{Neighbor, NeighborTable, SwarmCounters};

/// A nonce prefix as the published `sender_id`: lowercase hex, big-endian.
pub fn sender_id_hex(prefix: &[u8; NONCE_PREFIX_LEN]) -> String {
    prefix.iter().map(|b| format!("{b:02x}")).collect()
}

fn neighbor_row(slot: u8, n: &Neighbor, device_id: Option<&String>, now: Instant) -> SwarmNeighbor {
    let b = &n.beacon;
    // A no-fix beacon's position block is a placeholder, not a reading.
    let fix = |v: f64| b.gps_ok().then_some(v);
    SwarmNeighbor {
        slot,
        device_id: device_id.cloned(),
        seq_ms: b.seq_ms,
        lat: fix(b.lat_deg()),
        lon: fix(b.lon_deg()),
        alt_msl_m: fix(b.alt_msl_m()),
        vx_ms: fix(b.vx_ms()),
        vy_ms: fix(b.vy_ms()),
        vz_ms: fix(b.vz_ms()),
        heading_deg: fix(b.heading_deg()),
        armed: b.armed(),
        airborne: b.airborne,
        guided: b.guided(),
        emergency: b.emergency(),
        gps_ok: b.gps_ok(),
        hero: b.hero(),
        mode_precedence: b.precedence(),
        behaviour: b.behaviour,
        table_hash: Some(b.table_hash).filter(|h| *h != 0),
        stop_latched: b.stop_latched,
        stop_epoch: b.epoch,
        return_alt_m: b.return_alt_m(),
        ghost: n.is_stale(now),
        age_ms: n.age(now).as_millis() as u64,
        rssi_dbm: n.rssi_dbm,
        sender_id: sender_id_hex(&n.sender),
    }
}

/// Build the payload published on the swarm socket.
///
/// `device_ids` joins slot to identity. It is deliberately an argument rather than
/// state on the table: the table is fed by the radio and knows only slots, while
/// identities come from the ground station's fleet registry, and pushing the join
/// into the table would give it a second, slower-moving source of truth.
pub fn neighbors_payload(
    fleet_id: u16,
    table: &NeighborTable,
    device_ids: &BTreeMap<u8, String>,
    now: Instant,
) -> Value {
    let neighbors: Vec<SwarmNeighbor> = table
        .iter()
        .map(|(slot, n)| neighbor_row(*slot, n, device_ids.get(slot), now))
        .collect();
    let ghosts = neighbors.iter().filter(|n| n.ghost).count();
    let orders = table.orders();
    let directive = orders.orders(now).directive;
    value_of(&SwarmTable {
        fleet_id: Some(fleet_id),
        slot: Some(table.own_slot()),
        sender_id: table.own_sender().as_ref().map(sender_id_hex),
        slot_conflict: Some(table.slot_conflict(now)),
        fleet_key_bound: Some(table.fleet_key_bound()),
        swarm_stop: Some(SwarmStop {
            latched: orders.stopped(),
            epoch: orders.epoch(),
        }),
        directive: directive.map(|(d, left)| SwarmDirective {
            epoch: orders.directive_epoch(),
            mode: d.mode,
            formation: d.formation,
            spacing_m: d.spacing_m,
            goal: d.goal,
            slots: d.slots.iter().collect(),
            expires_in_ms: left.as_millis() as u64,
        }),
        own: table.own().copied(),
        counters: counters_of(table.counters(), neighbors.len() - ghosts, ghosts),
        neighbors,
        slots: device_ids
            .iter()
            .map(|(slot, device_id)| SwarmSlot {
                slot: *slot,
                device_id: device_id.clone(),
                return_alt_m: table.return_alt_m(*slot),
            })
            .collect(),
        radio: Some(SwarmRadio {
            open: table.radio_iface().is_some(),
            iface: table.radio_iface().map(str::to_string),
        }),
    })
}

fn value_of(table: &SwarmTable) -> Value {
    serde_json::to_value(table).expect("a table of plain fields serializes")
}

/// The counter block. `neighbors_now` and `ghosts_now` are counted off the rows
/// beside them rather than stored, so they can never disagree with them.
fn counters_of(c: SwarmCounters, neighbors_now: usize, ghosts_now: usize) -> SwarmTableCounters {
    SwarmTableCounters {
        beacons_tx: c.beacons_tx,
        beacons_rx: c.beacons_rx,
        beacons_bad_magic: c.beacons_bad_magic,
        beacons_bad_tag: c.beacons_bad_tag,
        beacons_replayed: c.beacons_replayed,
        beacons_slot_conflict: c.beacons_slot_conflict,
        beacons_stale_dropped: c.beacons_stale_dropped,
        neighbors_now: neighbors_now as u64,
        ghosts_now: ghosts_now as u64,
    }
}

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
    value_of(&SwarmTable::default())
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

/// Encode a payload as one newline-terminated JSON line, the swarm socket's frame.
pub fn encode_line(payload: &Value) -> Vec<u8> {
    let mut buf = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    buf.push(b'\n');
    buf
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
    "hero",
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

#[cfg(test)]
mod tests;
