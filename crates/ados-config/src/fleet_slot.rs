//! This node's own fleet slot (`video.wfb.fleet_slot`), read from operator config.
//!
//! The slot is the low 8 bits of the wfb `link_id`, so it is how a node is
//! addressed on the shared radio. Several processes need to know their own:
//! the radio to key its transmitters, and the MAVLink router to tell whether a
//! record broadcast to the whole fleet is about this node.
//!
//! Read-only: nothing here issues or negotiates a slot. The ground station
//! allocates slots at pair time and the value arrives in config. The reader
//! looks at the file as written rather than the schema-defaulted view: the
//! schema default is 0 (the ground station), and an unprovisioned node must not
//! read as one.

use std::path::Path;

use serde_json::Value;

/// This node's slot from the config file at `path`.
///
/// `Ok(None)` when the file is absent or names no slot. That is deliberately
/// distinct from slot 0: a node with no slot has not been provisioned, and a
/// caller deciding whether a fleet-wide broadcast is addressed to it must not
/// conclude "yes, I am the ground station" from an absent value. An unreadable
/// or unparseable file, or a slot that is not a number in `0..=255`, is an
/// error, logged once per distinct message like every other slice reader.
pub fn local_slot_from(path: &Path) -> Result<Option<u8>, String> {
    const WHAT: &str = "/video/wfb/fleet_slot";
    let slot = crate::schema::read_document(path).and_then(|doc| {
        match doc.as_ref().and_then(|d| d.pointer(WHAT)) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| format!("video.wfb.fleet_slot {v} is not a slot in 0..=255")),
        }
    });
    match &slot {
        Ok(_) => crate::clear_reported(WHAT),
        Err(e) => crate::report_error(WHAT, e),
    }
    slot
}

/// [`local_slot_from`] on the agent's config file.
pub fn local_slot() -> Result<Option<u8>, String> {
    local_slot_from(&ados_protocol::paths::config_path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::fleet_identity::SLOT_GROUND;

    fn slot(text: &str) -> Result<Option<u8>, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        local_slot_from(&path)
    }

    #[test]
    fn a_configured_slot_is_read() {
        assert_eq!(slot("video:\n  wfb:\n    fleet_slot: 3\n"), Ok(Some(3)));
        assert_eq!(
            slot("video:\n  wfb:\n    fleet_slot: 0\n"),
            Ok(Some(SLOT_GROUND))
        );
    }

    #[test]
    fn an_absent_slot_is_none_not_the_ground_station() {
        assert_eq!(slot(""), Ok(None));
        assert_eq!(slot("video:\n  wfb:\n    channel: 149\n"), Ok(None));
        assert_eq!(
            local_slot_from(Path::new("/nonexistent/ados/config.yaml")),
            Ok(None)
        );
    }

    #[test]
    fn malformed_config_or_slot_is_an_error() {
        assert!(slot("video: [not a map").is_err());
        assert!(slot("video:\n  wfb:\n    fleet_slot: 300\n").is_err());
        assert!(slot("video:\n  wfb:\n    fleet_slot: x\n").is_err());
    }
}
