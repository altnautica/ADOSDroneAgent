//! Who this drone is on the uplink every drone hears.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ados_link_model::config::{FIRST_DRONE_SLOT, FLEET_MAX_SLOTS};
use ados_protocol::aux_mux::DroneAddress;

/// This drone's own address on the uplink.
///
/// The slot is read from the config again once a second at most: joining and
/// pairing change it while the router runs, and the sticks alone arrive 50 times
/// a second.
pub struct OwnAddress {
    device_id: Arc<str>,
    config: PathBuf,
    read: Mutex<(Option<Instant>, Own)>,
}

/// What the config says this drone is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Own {
    /// The slot it was issued; `None` before one was.
    pub(super) slot: Option<u8>,
    /// What a frame for it carries. A drone with no slot of its own transmits on
    /// the first one, so a sender knows it there; its device id keeps it apart
    /// from the drone that holds that slot. `None` without a device id.
    pub(super) address: Option<DroneAddress>,
}

const OWN_SLOT_REREAD: Duration = Duration::from_secs(1);

impl OwnAddress {
    pub fn new(device_id: Arc<str>) -> Self {
        Self {
            device_id,
            config: ados_protocol::paths::config_path(),
            read: Mutex::default(),
        }
    }

    /// The last address that could be read. A config that cannot be read, such as
    /// one somebody is editing, is logged by its reader and changes nothing: the
    /// radio runs on the old slot as well.
    pub(super) fn get(&self) -> Own {
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, own) = &mut *read;
        if at.is_none_or(|at| at.elapsed() >= OWN_SLOT_REREAD) {
            *at = Some(Instant::now());
            if let Ok(slot) = ados_config::fleet_slot::local_slot_from(&self.config) {
                let issued = slot.filter(|slot| (1..=FLEET_MAX_SLOTS).contains(slot));
                let on = issued.unwrap_or(FIRST_DRONE_SLOT);
                *own = Own {
                    slot: issued,
                    address: (!self.device_id.is_empty())
                        .then(|| DroneAddress::new(on, &self.device_id)),
                };
            }
        }
        *own
    }

    #[cfg(test)]
    pub(super) fn known(address: Option<DroneAddress>) -> Self {
        let own = Own {
            slot: address.map(|a| a.slot),
            address,
        };
        Self {
            device_id: "".into(),
            config: PathBuf::new(),
            read: Mutex::new((Some(Instant::now()), own)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_config_keeps_the_address_and_an_unissued_drone_is_on_the_first_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let own = OwnAddress {
            config: path.clone(),
            ..OwnAddress::new("0a1b2c3d4e5f".into())
        };
        let read = |text: &str| {
            std::fs::write(&path, text).unwrap();
            own.read.lock().unwrap().0 = None;
            own.get()
        };
        let on = |slot| Some(DroneAddress::new(slot, "0a1b2c3d4e5f"));
        let issued = read("video:\n  wfb:\n    fleet_slot: 3\n");
        assert_eq!((issued.slot, issued.address), (Some(3), on(3)));
        for broken in [
            "video: [not a map",
            "video:\n  wfb:\n    fleet_slot: x\n",
            "a: b: c",
        ] {
            assert_eq!(read(broken), issued, "{broken}");
        }
        // Readable again, and it was given another slot, or none.
        let moved = read("video:\n  wfb:\n    fleet_slot: 4\n");
        assert_eq!(moved.address, on(4));
        let unissued = read("video:\n  wfb:\n    channel: 149\n");
        assert_eq!((unissued.slot, unissued.address), (None, on(1)));
    }
}
