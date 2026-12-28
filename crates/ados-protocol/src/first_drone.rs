//! Whether a ground station's radio key has reached a drone yet.
//!
//! A station with a long-range radio makes its fleet key by itself, so its
//! receivers are up before the first drone. Such a key pairs it with nobody,
//! and nothing in the key file says so. The supervisor therefore leaves a note
//! beside the key, naming it by fingerprint, and the first bind, join or
//! decoded drone removes the note. Until then the station is ready and has no
//! drone: it keeps looking for one, and a key from another station may still
//! replace its own.

use std::path::Path;

use crate::pair_proof::{blob_fingerprint, WFB_KEY_DIR};

/// The note's name in the radio key directory.
pub const AWAITS_DRONE_FILE: &str = "awaits-drone";

/// The note on a ground station.
pub fn awaits_drone_path() -> String {
    format!("{WFB_KEY_DIR}/{AWAITS_DRONE_FILE}")
}

/// Whether `note` is about the station's radio key `radio`. A note about any
/// other key is a leftover and says nothing.
pub fn awaits_drone(note: Option<&[u8]>, radio: Option<&[u8]>) -> bool {
    let named = note.map(<[u8]>::trim_ascii);
    let held = radio.and_then(blob_fingerprint);
    held.is_some_and(|held| named == Some(held.as_bytes()))
}

/// [`awaits_drone`] for the ground station whose radio keys are in `key_dir`.
pub fn awaits_drone_in(key_dir: &Path) -> bool {
    let read = |name: &str| std::fs::read(key_dir.join(name)).ok();
    awaits_drone(
        read(AWAITS_DRONE_FILE).as_deref(),
        read("rx.key").as_deref(),
    )
}

/// Record that the key in `key_dir` is going to a drone.
pub fn drone_found_in(key_dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(key_dir.join(AWAITS_DRONE_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_station_waits_until_its_own_key_reached_a_drone() {
        let dir = tempfile::tempdir().unwrap();
        let (key, note) = (
            dir.path().join("rx.key"),
            dir.path().join(AWAITS_DRONE_FILE),
        );
        assert!(!awaits_drone_in(dir.path()), "no key at all");
        std::fs::write(&key, [7u8; 64]).unwrap();
        assert!(!awaits_drone_in(dir.path()), "a key that came from a bind");
        let name = blob_fingerprint(&[7u8; 64]).unwrap();
        std::fs::write(&note, format!("{name}\n")).unwrap();
        assert!(awaits_drone_in(dir.path()));

        // Another key took its place, and the note is about the old one.
        std::fs::write(&key, [8u8; 64]).unwrap();
        assert!(!awaits_drone_in(dir.path()));
        std::fs::write(&key, [7u8; 64]).unwrap();

        drone_found_in(dir.path()).unwrap();
        assert!(!awaits_drone_in(dir.path()));
        drone_found_in(dir.path()).unwrap();
    }
}
