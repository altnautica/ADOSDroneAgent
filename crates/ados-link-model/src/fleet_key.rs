//! The fleet's one radio keypair, as a ground station holds it.
//!
//! Every drone of a fleet runs on the same keypair: the radio addresses tell
//! the drones apart, not the key. The ground station's half is its radio key
//! (`rx.key`, the same bytes as the key generator's `gs.key`) and the half
//! every drone receives is `drone.key`. A second drone gets the pair the
//! station already holds; a fresh pair cuts off every drone paired before it.
//!
//! Each file is its holder's X25519 secret followed by the other side's public
//! key, so two files can be proven to belong together before one is handed out.

use std::io::ErrorKind;
use std::path::Path;

use crate::keys::{drone_key, wfb_rx_key, DRONE_KEY_BYTES};

const SECRET_BYTES: usize = 32;

/// The two halves of one keypair, proven to belong together.
#[derive(Clone, PartialEq, Eq)]
pub struct FleetKeypair {
    /// The ground station's half.
    pub gs: [u8; DRONE_KEY_BYTES],
    /// The half every drone of the fleet holds.
    pub drone: [u8; DRONE_KEY_BYTES],
}

/// Never prints key material.
impl std::fmt::Debug for FleetKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetKeypair").finish_non_exhaustive()
    }
}

impl FleetKeypair {
    /// The pair `gs` and `drone` make, `None` unless both are whole key files
    /// and each names the other's public key.
    pub fn matched(gs: &[u8], drone: &[u8]) -> Option<Self> {
        let gs: [u8; DRONE_KEY_BYTES] = gs.try_into().ok()?;
        let drone: [u8; DRONE_KEY_BYTES] = drone.try_into().ok()?;
        (gs[SECRET_BYTES..] == public_of(&drone) && drone[SECRET_BYTES..] == public_of(&gs))
            .then_some(Self { gs, drone })
    }
}

/// The public key of the secret a key file starts with.
fn public_of(file: &[u8; DRONE_KEY_BYTES]) -> [u8; SECRET_BYTES] {
    let mut secret = [0u8; SECRET_BYTES];
    secret.copy_from_slice(&file[..SECRET_BYTES]);
    x25519_dalek::x25519(secret, x25519_dalek::X25519_BASEPOINT_BYTES)
}

/// The station runs on a fleet key whose drone half it does not hold, so it
/// has nothing to give another drone. A key installed from another ground
/// station arrives this way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoDroneHalf;

/// The public name of the key the drones of a fleet run on, from the ground
/// station's radio key; `None` for a file that is no key.
pub fn name_of_station_key(station: &[u8]) -> Option<String> {
    (station.len() == DRONE_KEY_BYTES).then(|| hex(&station[SECRET_BYTES..]))
}

/// The same name from a drone's own key file.
pub fn name_of_drone_key(drone: &[u8]) -> Option<String> {
    let drone: &[u8; DRONE_KEY_BYTES] = drone.try_into().ok()?;
    Some(hex(&public_of(drone)))
}

/// The name of the key this ground station's radio runs on; `None` while it has
/// none.
pub fn name_in_use() -> std::io::Result<Option<String>> {
    Ok(read(&wfb_rx_key())?.and_then(|key| name_of_station_key(&key)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The fleet keypair a ground station holds, from the content of its key files
/// (`None` for an absent one). `Ok(None)` when it holds none, the only case in
/// which a bind may generate one unasked.
///
/// The radio key decides which fleet the station serves. Without one (the
/// station was unpaired) the pair its key generator left in `gs.key` and
/// `drone.key` is still the key of every drone it paired.
pub fn held(
    radio: Option<&[u8]>,
    gs: Option<&[u8]>,
    drone: Option<&[u8]>,
) -> Result<Option<FleetKeypair>, NoDroneHalf> {
    let with_drone = |half: &[u8]| FleetKeypair::matched(half, drone?);
    match radio.filter(|k| k.len() == DRONE_KEY_BYTES) {
        Some(radio) => with_drone(radio).map(Some).ok_or(NoDroneHalf),
        None => Ok(gs.and_then(with_drone)),
    }
}

/// The keypair this station's radio runs on: its radio key with the drone half
/// beside it. `Ok(None)` while the station has no radio key.
pub fn in_use() -> std::io::Result<Result<Option<FleetKeypair>, NoDroneHalf>> {
    in_use_at(&wfb_rx_key(), &drone_key())
}

/// [`in_use`] on explicit paths.
pub fn in_use_at(
    radio: &Path,
    drone: &Path,
) -> std::io::Result<Result<Option<FleetKeypair>, NoDroneHalf>> {
    Ok(held(read(radio)?.as_deref(), None, read(drone)?.as_deref()))
}

/// A key file's content, `None` when there is no such file. Any other failure
/// is an error: a key that cannot be read is not an absent one.
fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keypair made from two secrets: `(gs, drone)`.
    fn pair(seed: u8) -> (Vec<u8>, Vec<u8>) {
        let (gs, drone) = ([seed; 32], [seed.wrapping_add(1); 32]);
        let public = |s| x25519_dalek::x25519(s, x25519_dalek::X25519_BASEPOINT_BYTES);
        ([gs, public(drone)].concat(), [drone, public(gs)].concat())
    }

    #[test]
    fn only_two_halves_of_one_pair_match() {
        let (gs, drone) = pair(10);
        let (other_gs, other_drone) = pair(20);
        assert!(FleetKeypair::matched(&gs, &drone).is_some());
        assert!(FleetKeypair::matched(&gs, &other_drone).is_none());
        assert!(FleetKeypair::matched(&other_gs, &drone).is_none());
        assert!(FleetKeypair::matched(&drone, &gs).is_some_and(|p| p.gs[..] == drone[..]));
        assert!(FleetKeypair::matched(&gs[..63], &drone).is_none());
    }

    #[test]
    fn both_halves_of_a_pair_give_the_same_name() {
        let ((gs, drone), (_, other)) = (pair(10), pair(20));
        let name = name_of_station_key(&gs);
        assert!(name.is_some());
        assert_eq!(name, name_of_drone_key(&drone));
        assert_ne!(name, name_of_drone_key(&other));
        assert_eq!(name_of_drone_key(&drone[..63]), None);
    }

    #[test]
    fn the_radio_key_decides_which_pair_is_held() {
        let (gs, drone) = pair(10);
        let (stale_gs, stale_drone) = pair(20);
        let same =
            |r: Result<Option<FleetKeypair>, NoDroneHalf>| r.unwrap().unwrap().gs[..] == gs[..];
        // An installed key without the generator's own copy beside it.
        assert!(same(held(Some(&gs), None, Some(&drone))));
        assert!(same(held(Some(&gs), Some(&stale_gs), Some(&drone))));
        // Unpaired, with the generated pair still there.
        assert!(same(held(None, Some(&gs), Some(&drone))));
        assert!(same(held(Some(&gs[..10]), Some(&gs), Some(&drone))));
        // A radio key alone, or beside another fleet's half, gives a drone nothing.
        assert_eq!(held(Some(&gs), Some(&gs), None), Err(NoDroneHalf));
        assert_eq!(
            held(Some(&gs), Some(&stale_gs), Some(&stale_drone)),
            Err(NoDroneHalf)
        );
        // Nothing held.
        assert_eq!(held(None, None, None), Ok(None));
        assert_eq!(held(None, Some(&stale_gs), Some(&drone)), Ok(None));
    }

    #[test]
    fn an_unreadable_key_is_not_an_absent_one() {
        let dir = tempfile::tempdir().unwrap();
        let (radio, shared) = (dir.path().join("rx.key"), dir.path().join("drone.key"));
        assert_eq!(in_use_at(&radio, &shared).unwrap(), Ok(None));
        // A directory where the key should be cannot be read as a file.
        std::fs::create_dir(&radio).unwrap();
        assert!(in_use_at(&radio, &shared).is_err());
        std::fs::remove_dir(&radio).unwrap();
        let (gs, drone) = pair(10);
        std::fs::write(&radio, &gs).unwrap();
        std::fs::write(&shared, &drone).unwrap();
        let held = in_use_at(&radio, &shared).unwrap().unwrap().unwrap();
        assert_eq!(held.drone[..], drone[..]);
        assert_eq!(format!("{held:?}"), "FleetKeypair { .. }");
    }
}
