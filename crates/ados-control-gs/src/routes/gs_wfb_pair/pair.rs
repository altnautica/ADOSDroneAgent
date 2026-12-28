//! `POST /api/v1/ground-station/wfb/pair`: install the GS rx-side key.

use super::*;
use ados_groundlink::FleetSlot;
use ados_link_model::fleet_key::FleetKeypair;
use ados_protocol::first_drone::{awaits_drone_in, drone_found_in};

/// The `POST .../wfb/pair` body: a base64 `blob_b64` (the 64-byte wfb-ng
/// key), the `drone_device_id` the fleet slot is issued to (required; it is
/// `Option` only so a missing id is the route's own 400 rather than a 422), an
/// optional `shared_key_b64`, and the legacy `pair_key` kept only so an old
/// client gets a clear 400 instead of a 422.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct PairRequest {
    #[serde(default)]
    pub blob_b64: Option<String>,
    #[serde(default)]
    pub drone_device_id: Option<String>,
    /// The OTHER half of the generated pair, base64-encoded.
    ///
    /// `wfb_keygen` produces two files and the radio bind distributes the
    /// drone's half to both ends, so after a bind both rigs hold it
    /// byte-identically. That shared copy is what the presence beacon's HMAC
    /// key is derived from, and deriving it from anything else was tried once
    /// and silently dropped every beacon, which is why the resolver carries a
    /// standing warning against it.
    ///
    /// This route only ever received the ground station's own half, so a fleet
    /// paired through the API had no shared copy at all: the hop supervisor
    /// found no key, could not parse a beacon, and the ground never began
    /// receiving. Supplying this closes that. Absent, the route behaves exactly
    /// as before -- the radio bind remains the path that distributes it.
    #[serde(default)]
    pub shared_key_b64: Option<String>,
    #[serde(default)]
    pub pair_key: Option<String>,
}

/// Where the shared half lives, and the only file the beacon HMAC is derived
/// from.
pub(super) const SHARED_KEY_PATH: &str = "/etc/drone.key";

/// Serializes every load-modify-persist of the fleet registry in this process:
/// the pair route, the slot release and the enrolment reconciler all allocate or
/// release against `fleet.json`, and two unlocked read-modify-writes would hand
/// one slot to two drones or drop a release. Held only around the synchronous
/// load/mutate/persist, never across an await.
pub(crate) static FLEET_REGISTRY_WRITE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Take the registry write lock.
pub(crate) fn fleet_registry_write() -> parking_lot::MutexGuard<'static, ()> {
    FLEET_REGISTRY_WRITE.lock()
}

/// Decode and size-check the supplied shared half before anything is changed,
/// because a short or truncated key would derive a wrong HMAC and reproduce the
/// silent beacon-drop this exists to prevent -- and a wrong key is harder to
/// notice than a missing one, since the resolver at least warns about missing.
pub(super) fn decode_shared_key(b64: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("shared key is not valid base64: {e}"))?;
    if bytes.len() as u64 != WFB_KEY_FILE_BYTES {
        return Err(format!(
            "shared key is {} bytes, expected {WFB_KEY_FILE_BYTES}",
            bytes.len()
        ));
    }
    Ok(bytes)
}

/// Decode the pair blob and check it is one wfb-ng key file: the 400
/// `E_BLOB_BASE64` for bad base64, the 400 `E_INVALID_KEY_BLOB` for a wrong
/// length, the same codes the command socket's `pair_keypair` op returns.
pub(super) fn decode_pair_blob(b64: &str) -> Result<Vec<u8>, Box<Response>> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| {
            Box::new(ados_control_core::routes::error::nested(
                StatusCode::BAD_REQUEST,
                json!({"code": "E_BLOB_BASE64", "message": e.to_string()}),
            ))
        })?;
    if bytes.len() as u64 != WFB_KEY_FILE_BYTES {
        return Err(Box::new(ados_control_core::routes::error::nested(
            StatusCode::BAD_REQUEST,
            json!({
                "code": "E_INVALID_KEY_BLOB",
                "message": format!("key blob is {} bytes, expected {WFB_KEY_FILE_BYTES}", bytes.len()),
            }),
        )));
    }
    Ok(bytes)
}

/// What became of a supplied shared half, reported on the pair reply so the
/// caller sees whether the beacon key is in place.
pub(super) fn install_shared_key(
    path: &std::path::Path,
    bytes: &[u8],
    joining: bool,
) -> &'static str {
    match std::fs::read(path) {
        Ok(existing) if existing == bytes => return "unchanged",
        // A fleet join proved it holds the installed fleet key; a different
        // shared half would re-key every member's beacon, so it is refused
        // rather than overwritten. A fresh install is a new fleet and replaces it.
        Ok(_) if joining => return "mismatch",
        _ => {}
    }
    match write_secret_0600(path, bytes) {
        Ok(()) => {
            tracing::info!("wfb_shared_key_installed");
            "installed"
        }
        Err(e) => {
            tracing::warn!(error = %e, "wfb_shared_key_install_failed");
            "write_failed"
        }
    }
}

/// The station's own key, which no drone had, was answered with `blob`: forget
/// that it waits for a drone, and unless `blob` is that very key drop the shared
/// half that belonged to it, which would sign beacons no member can read.
pub(super) fn drop_own_key(
    blob: &[u8],
    radio: &std::path::Path,
    shared: &std::path::Path,
) -> std::io::Result<()> {
    if let Some(key_dir) = radio.parent() {
        drone_found_in(key_dir)?;
    }
    if std::fs::read(shared).is_ok_and(|half| FleetKeypair::matched(blob, &half).is_some()) {
        return Ok(());
    }
    match std::fs::remove_file(shared) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Write a key file atomically, created 0600 so no other local account can
/// read the beacon key (the default umask would leave it world-readable).
pub(super) fn write_secret_0600(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    ados_protocol::sidecar::write_atomic(path, bytes, 0o600)
}

/// The device id a pair is issued to, or the 400 that refuses it.
///
/// A slot is issued TO a device and `FleetRegistry::allocate` is idempotent by
/// device id, so without one every re-pair would burn a fresh slot until the
/// fleet reported full. A blank or one-character id is refused too: stored as
/// given, it could never be matched to the id the aircraft beacons for itself.
pub(super) fn pair_device_id(raw: Option<String>) -> Result<String, Box<Response>> {
    let Some(id) = raw.filter(|s| !s.is_empty()) else {
        return Err(Box::new(ados_control_core::routes::error::nested(
            StatusCode::BAD_REQUEST,
            json!({
                "code": "E_DEVICE_ID_REQUIRED",
                "message": "drone_device_id is required: a fleet slot is issued to a device and re-pairing is matched by it",
            }),
        )));
    };
    if !ados_groundlink::is_valid_device_id(&id) {
        return Err(Box::new(ados_control_core::routes::error::nested(
            StatusCode::BAD_REQUEST,
            json!({
                "code": "E_DEVICE_ID_INVALID",
                "message": "drone_device_id must be 8 to 32 characters of letters, digits, '-', '_' or '.'",
            }),
        )));
    }
    Ok(id)
}

/// `POST .../wfb/pair` →
/// `{paired,paired_with_device_id,paired_at,fingerprint,role,fleet_slot,slots}`.
///
/// Guards in order: profile, deprecated-`pair_key`, missing-blob, missing or
/// malformed `drone_device_id`, blob base64 decode, blob length, the optional
/// shared half, then the FLEET gate.
///
/// A fleet is one trust domain sharing one keypair — `channel_id` separates the
/// drones, not the key — so a second drone presenting the SAME blob is a normal
/// fleet join, not a conflict. The gate is therefore on the bytes, not on
/// presence:
///
/// * key absent, or one the station made for itself that no drone has yet →
///   install it through the command socket's `pair_keypair` op,
///   then allocate a slot;
/// * key present and byte-identical → the fleet key is already installed;
///   allocate a slot and return 200 WITHOUT re-forwarding the install (a
///   re-install stops and restarts the receive unit, blipping every drone's
///   video for a write that changes nothing);
/// * key present and different → 409 `E_FLEET_KEY_MISMATCH`; installing it
///   would deafen every already-paired drone;
/// * no slot free → 409 `E_FLEET_FULL`.
///
/// A base64 fault is the 400 `E_BLOB_BASE64`, a wrong length the 400
/// `E_INVALID_KEY_BLOB`, an IO fault the 500 `E_PAIR_FAILED`. An unreachable
/// socket degrades to a 503 (the front owns no key-install seam itself).
pub async fn post_wfb_pair(
    State(_state): State<AppState>,
    Json(req): Json<PairRequest>,
) -> Response {
    // The typed `pair_key` is no longer supported; surface a clear 400 when an
    // old client sends it without a blob.
    let blob_present = req
        .blob_b64
        .as_deref()
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if req
        .pair_key
        .as_deref()
        .map(|s| !s.is_empty())
        .unwrap_or(false)
        && !blob_present
    {
        return ados_control_core::routes::error::nested(
            StatusCode::BAD_REQUEST,
            json!({
                "code": "E_PAIR_KEY_DEPRECATED",
                "message": "typed pair_key is no longer supported; pass blob_b64 (base64 of 64-byte wfb-ng key) or use POST /api/wfb/pair/local-bind",
            }),
        );
    }
    let Some(blob_b64) = req.blob_b64.filter(|s| !s.is_empty()) else {
        return ados_control_core::routes::error::nested(
            StatusCode::BAD_REQUEST,
            json!({"code": "E_BLOB_REQUIRED"}),
        );
    };

    let device_id = match pair_device_id(req.drone_device_id) {
        Ok(id) => id,
        Err(resp) => return *resp,
    };

    // Decode and size-check here as well as in the socket op: the byte-identity
    // gate below compares the presented key against the installed one, so a
    // malformed blob must be refused before it. A wrong-length key used to reach
    // the gate and read as a 409 fleet mismatch on a paired station, or reserve
    // and then roll back a slot on an unpaired one.
    let blob = match decode_pair_blob(&blob_b64) {
        Ok(b) => b,
        Err(resp) => return *resp,
    };

    // The optional shared half is validated before anything changes, so a
    // malformed key is a clean 400 rather than a pair that silently stays deaf.
    let shared_key = match req.shared_key_b64.as_deref().map(decode_shared_key) {
        None => None,
        Some(Ok(bytes)) => Some(bytes),
        Some(Err(message)) => {
            return ados_control_core::routes::error::nested(
                StatusCode::BAD_REQUEST,
                json!({"code": "E_SHARED_KEY_INVALID", "message": message}),
            )
        }
    };

    // Fleet-key gate. `installed` is the on-disk fleet key, if any. A key this
    // station made for itself and no drone has yet is no fleet's: the presented
    // one takes its place.
    let own_key = awaits_drone_in(&ados_link_model::keys::wfb_key_dir());
    let installed = (gs_pair_status().paired && !own_key)
        .then(|| std::fs::read(rx_key_path()).ok())
        .flatten();
    let joining = installed.is_some();
    if installed.as_ref().is_some_and(|existing| *existing != blob) {
        // A caller presenting a DIFFERENT key has just proved it does not
        // belong to this fleet, so it learns only that the key does not
        // match. This used to answer with the peer device id and the whole
        // slot table — every member's device id, slot and pairing time —
        // handing the fleet's roster to the one caller shown not to hold
        // its key. The successful path still returns the table, because a
        // caller with the right key is in the fleet already.
        return ados_control_core::routes::error::nested(
            StatusCode::CONFLICT,
            json!({
                "code": "E_FLEET_KEY_MISMATCH",
                "message": "this ground station already holds a different fleet key; unpair before pairing a different fleet",
            }),
        );
    }

    // Issue the slot BEFORE installing anything. Idempotent by device id, so a
    // re-pair returns the slot the drone already holds and never renumbers one
    // that may be airborne. Reserving first means a full fleet or a registry
    // that cannot be persisted refuses the pair with nothing installed, rather
    // than leaving a key on the station behind an error reply.
    let (slot, before) = {
        let _write = fleet_registry_write();
        let mut registry = load_registry();
        let before = Before::of(&registry, &device_id);
        let fleet = registry.clone();
        let Some(slot) = registry.allocate(&device_id) else {
            return ados_control_core::routes::error::nested(
                StatusCode::CONFLICT,
                json!({
                    "code": "E_FLEET_FULL",
                    "message": registry.full_message(),
                    "slots": slot_table(&registry),
                }),
            );
        };
        let path = std::path::Path::new(FLEET_REGISTRY_PATH);
        crate::routes::gs_fleet_select::keep_only_drone(path, &fleet, &registry);
        if let Err(e) = registry.persist(path) {
            // The slot exists only in memory now, so the next pair would re-issue
            // it to a different drone and put two transmitters on one
            // channel_id. Refuse rather than return an assignment the ground
            // station will not honour.
            tracing::error!(error = %e, device_id = %device_id, slot, "fleet_registry_persist_failed");
            return ados_control_core::routes::error::nested(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "code": "E_FLEET_PERSIST_FAILED",
                    "message": e.to_string(),
                }),
            );
        }
        (slot, before)
    };

    let mut body = if joining {
        // Byte-identical: the fleet key is already installed. Skip the install.
        Map::new()
    } else {
        // Forward the install. The socket's pair_keypair op decodes +
        // validates the blob, writes rx.key + the pair state, drops the
        // sentinel, and restarts the receive unit; its reply carries the
        // install body.
        let request = GroundlinkCommand::PairKeypair {
            blob_b64: Some(blob_b64.to_string()),
            peer_device_id: Some(device_id.to_string()),
        };
        let outcome = match groundlink_cmd_roundtrip(&request).await {
            Some(reply) => split_reply(reply).map_err(map_pair_error),
            None => Err(socket_unavailable("E_PAIR_FAILED")),
        };
        match outcome {
            Ok(b) => b,
            Err(resp) => {
                // Nothing was installed, so the slot reserved for this attempt
                // must not outlive it.
                before.restore(&device_id);
                return resp;
            }
        }
    };

    if own_key {
        let shared = std::path::Path::new(SHARED_KEY_PATH);
        if let Err(e) = drop_own_key(&blob, &rx_key_path(), shared) {
            tracing::warn!(error = %e, "own_fleet_key_drop_failed");
        }
    }

    // Persist the shared half before the reply, so a caller that supplies it
    // gets a ground station whose hop supervisor can actually parse a beacon
    // rather than one that pairs and then stays deaf.
    let shared_key_outcome = shared_key
        .map(|bytes| install_shared_key(std::path::Path::new(SHARED_KEY_PATH), &bytes, joining));

    // The fleet fields ride on top of the install body so an existing consumer of
    // `{paired, paired_with_device_id, paired_at, fingerprint, role}` is unchanged.
    // On the already-installed path the body starts empty, so fill the same keys.
    if body.is_empty() {
        body.insert("paired".to_string(), json!(true));
        body.insert("paired_with_device_id".to_string(), json!(device_id));
        body.insert("role".to_string(), json!("gs"));
        body.insert(
            "fingerprint".to_string(),
            json!(key_fingerprint(&rx_key_path())),
        );
        body.insert("paired_at".to_string(), Value::Null);
    }
    // Re-read the roster: a concurrent pair may have landed while the install
    // was in flight.
    let registry = {
        let _write = fleet_registry_write();
        load_registry()
    };
    body.insert("fleet_slot".to_string(), json!(slot));
    body.insert("slots".to_string(), json!(slot_table(&registry)));
    if let Some(outcome) = shared_key_outcome {
        body.insert("shared_key".to_string(), json!(outcome));
    }
    Json(Value::Object(body)).into_response()
}

/// What a drone's registration was before a pair attempt.
enum Before {
    Registered,
    /// It was removed without confirming, and its slot kept back for it.
    Reserved(Box<FleetSlot>),
    Unknown,
}

impl Before {
    fn of(registry: &FleetRegistry, device_id: &str) -> Self {
        let reserved = registry.reserved().find(|(s, _)| s.device_id == device_id);
        match reserved {
            Some((slot, _)) => Self::Reserved(Box::new(slot.clone())),
            None if registry.slot_of(device_id).is_some() => Self::Registered,
            None => Self::Unknown,
        }
    }

    /// Undo what an attempt whose key install failed did to the registry. A
    /// persist failure here is logged: the slot stays held by a drone that never
    /// paired, which removing the drone clears.
    fn restore(self, device_id: &str) {
        let _write = fleet_registry_write();
        let mut registry = load_registry();
        match self {
            Self::Registered => return,
            Self::Reserved(slot) => registry.put_back(*slot),
            Self::Unknown => {
                registry.release(device_id);
            }
        }
        if let Err(e) = registry.persist(std::path::Path::new(FLEET_REGISTRY_PATH)) {
            tracing::error!(error = %e, device_id = %device_id, "fleet_slot_rollback_persist_failed");
        }
    }
}

/// Map a `pair_keypair` failure reply to the status + body. The op returns
/// `E_BLOB_BASE64` for an undecodable blob, `E_INVALID_KEY_BLOB` for a wrong length
/// (both 400), and `E_PAIR_FAILED` for an IO fault (500). An unexpected code is
/// treated as a 500 `E_PAIR_FAILED` (the catch-all).
pub(super) fn map_pair_error(err: SocketError) -> Response {
    let (status, code) = match err.code.as_str() {
        "E_BLOB_BASE64" => (StatusCode::BAD_REQUEST, "E_BLOB_BASE64"),
        "E_INVALID_KEY_BLOB" => (StatusCode::BAD_REQUEST, "E_INVALID_KEY_BLOB"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "E_PAIR_FAILED"),
    };
    let mut error = Map::new();
    error.insert("code".to_string(), json!(code));
    if let Some(msg) = err.message {
        error.insert("message".to_string(), json!(msg));
    }
    ados_control_core::routes::error::nested(status, Value::Object(error))
}
