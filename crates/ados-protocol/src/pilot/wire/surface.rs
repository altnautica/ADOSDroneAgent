//! What an operator surface's frame says beside its op: which surface sent it,
//! and which drone it is for.

use super::PilotWireError;

/// The longest surface instance id the pilot keeps.
pub const SID_MAX_LEN: usize = 64;

/// The surface instance id (`sid`) a client frame carries: one per app
/// process or browser tab, kept across reconnects, so the pilot can watch
/// each operator instance's link on its own. `None` for a frame without one
/// (an older surface) or with an empty or over-long id.
pub fn surface_sid(body: &[u8]) -> Option<String> {
    sid_of(&rmpv::decode::read_value(&mut &body[..]).ok()?)
}

/// The top-level `key` of a message map.
pub(super) fn entry<'a>(value: &'a rmpv::Value, key: &str) -> Option<&'a rmpv::Value> {
    value
        .as_map()?
        .iter()
        .find(|(k, _)| k.as_str() == Some(key))
        .map(|(_, v)| v)
}

pub(super) fn sid_of(value: &rmpv::Value) -> Option<String> {
    entry(value, "sid")
        .and_then(rmpv::Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= SID_MAX_LEN)
        .map(str::to_owned)
}

/// The ops an operator surface may send, each of which may name the drone it
/// is for in `target_device`.
pub const SURFACE_OPS: &[&str] = &[
    "input",
    "release",
    "session.take",
    "hb",
    "bye",
    "action",
    "subscribe",
];

/// No drone was named and there is not exactly one registered.
pub const TARGET_REQUIRED: &str = "target_required";
/// The named drone is not registered here.
pub const TARGET_UNKNOWN: &str = "target_unknown";
/// The named drone is known but no link reaches it now.
pub const TARGET_UNREACHABLE: &str = "target_unreachable";
/// The drone is on the radio and its software is older than the channel commands
/// for one drone go on: it would ignore them.
pub const TARGET_OUTDATED: &str = "target_outdated";
/// The action left the ground station and the drone has not answered: it may have
/// been carried out or not.
pub const DELIVERY_UNKNOWN: &str = "delivery_unknown";
/// A drone's own pilot was sent a frame that names another drone.
pub const TARGET_MISMATCH: &str = "target_mismatch";

/// The longest device id a frame may name.
const DEVICE_ID_MAX_LEN: usize = 64;

/// The device id a surface's frame is for; `None` when the frame names no
/// drone. A drone is never named by its MAVLink system id: two may share one,
/// and it changes hands. A frame that still does, or whose device id is not
/// one, is malformed rather than for nobody, so a wrong target is never read as
/// "the only drone".
pub(super) fn target_of(op: &str, value: &rmpv::Value) -> Result<Option<String>, PilotWireError> {
    if !SURFACE_OPS.contains(&op) {
        return Ok(None);
    }
    let malformed = |err: &str| PilotWireError::Malformed {
        op: op.to_owned(),
        err: err.to_owned(),
    };
    if entry(value, "target").is_some_and(|t| !t.is_nil()) {
        return Err(malformed(
            "a drone is named by target_device, not by target",
        ));
    }
    match entry(value, "target_device") {
        None | Some(rmpv::Value::Nil) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|id| (1..=DEVICE_ID_MAX_LEN).contains(&id.len()))
            .filter(|id| id.bytes().all(|b| b.is_ascii_graphic()))
            .map(|id| Some(id.to_owned()))
            .ok_or_else(|| malformed("target_device is not a device id")),
    }
}
