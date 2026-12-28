//! The drone a ground station's own controls and screens follow.
//!
//! A ground station holds a fleet, but it has one cockpit, one plugged-in
//! controller and one front panel. The operator says which drone they are about;
//! the choice is one small file, so it outlives a restart of any service and of
//! the box. Only `ados-control` writes it, on `POST
//! /api/v1/ground-station/fleet/select` and when a second drone joins the fleet;
//! every other process reads it.
//!
//! What the choice means depends on who asks:
//!
//! * [`chosen`] is for controls. It never guesses: with several drones and none
//!   selected there is none.
//! * [`shown`] is for screens, where some picture beats none: it falls back to
//!   the lowest slot.

use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Where the choice is kept. Beside the slot registry, which outlives a reboot
/// too.
pub const SELECTION_FILE: &str = "/var/lib/ados/fleet-selection.json";

const VERSION: u8 = 1;

/// The file's body. Fields in sorted wire order.
#[derive(Debug, Serialize, Deserialize)]
struct Body {
    device_id: String,
    v: u8,
}

/// The device id the operator selected, as kept at `path`. `None` when nothing
/// is, or the file cannot be read as a selection.
pub fn load(path: &Path) -> Option<String> {
    let body: Body = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (body.v == VERSION && !body.device_id.is_empty()).then_some(body.device_id)
}

/// Keep `device_id` as the choice at `path`, or forget it with `None`.
pub fn store(path: &Path, device_id: Option<&str>) -> io::Result<()> {
    let Some(device_id) = device_id else {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    let body = Body {
        device_id: device_id.to_string(),
        v: VERSION,
    };
    ados_protocol::sidecar::write_json_atomic(path, &body, 0o644)
}

/// The drone of `fleet` that is selected, else the only one there is. A choice
/// left behind by a drone that was removed is no choice.
pub fn chosen<'a, T>(
    fleet: &'a [T],
    selected: Option<&str>,
    device_id: impl Fn(&T) -> &str,
) -> Option<&'a T> {
    let named = fleet.iter().find(|d| Some(device_id(d)) == selected);
    match (named, fleet) {
        (None, [only]) => Some(only),
        (named, _) => named,
    }
}

/// [`chosen`], else the first of `fleet`, which every list of drones keeps in
/// slot order.
pub fn shown<'a, T>(
    fleet: &'a [T],
    selected: Option<&str>,
    device_id: impl Fn(&T) -> &str,
) -> Option<&'a T> {
    chosen(fleet, selected, device_id).or(fleet.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_outlives_the_process_and_can_be_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet-selection.json");
        assert_eq!(load(&path), None);
        store(&path, Some("drone-0002")).unwrap();
        assert_eq!(load(&path).as_deref(), Some("drone-0002"));
        store(&path, None).unwrap();
        assert_eq!(load(&path), None);
        // Nothing to forget is not a failure.
        store(&path, None).unwrap();
        for bad in [
            "{not json",
            r#"{"v":9,"device_id":"a"}"#,
            r#"{"v":1,"device_id":""}"#,
        ] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(load(&path), None, "{bad}");
        }
    }

    #[test]
    fn controls_never_guess_and_screens_show_the_lowest_slot() {
        let id = String::as_str;
        let two = ["a", "b"].map(String::from);
        let (a, b) = (Some(&two[0]), Some(&two[1]));
        assert_eq!(chosen(&two, Some("b"), id), b);
        assert_eq!(chosen(&two, None, id), None);
        assert_eq!(chosen(&two, Some("gone"), id), None);
        assert_eq!(shown(&two, Some("gone"), id), a);
        assert_eq!(shown(&two, Some("b"), id), b);
        assert_eq!(chosen(&two[..1], Some("gone"), id), a);
        assert_eq!(shown(&two[..0], Some("a"), id), None);
    }
}
