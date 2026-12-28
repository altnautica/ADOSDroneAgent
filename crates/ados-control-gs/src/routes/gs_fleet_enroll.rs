//! Register a drone in the fleet registry however it was paired.
//!
//! ## The gap this closes
//!
//! A slot is issued to a drone that names itself: by the pair route
//! (`gs_wfb_pair`), which an operator drives, and by the join route
//! (`gs_fleet_join`), which a drone on this station's hotspot asks. Both call
//! [`FleetRegistry::allocate`] and persist.
//!
//! Neither covers a drone paired by radio alone. The supervisor's auto-bind
//! runs unattended on first boot and calls `start_local_bind(role, None, ...)`
//! — no peer device id, because there is nobody to name one and the bind is a
//! two-party radio rendezvous rather than an addressed request. `allocate` is
//! keyed on a device id, so auto-bind cannot call it and never has.
//!
//! The result is a fleet that works and a registry that is empty. Everything
//! keyed on the registry is then inert without appearing broken: the slot
//! reconciler has nothing to deliver, and the per-pair relay secret — which is
//! stored on the registry entry — is never minted, so the credential that
//! distinguishes a drone's own ground station from anything else on the air
//! does not exist for any auto-bound pair.
//!
//! ## Why the beacon is the right source
//!
//! The ground station learns a peer's device id from the presence beacon, and
//! that is the only place it appears for an auto-bound pair. Decoding a beacon
//! requires the shared fleet keypair: wfb-ng authenticates and decrypts before
//! a frame is ever handed up, so a peer that shows up here has already proved
//! possession of the key.
//!
//! That is the SAME gate the pair route applies. `gs_wfb_pair` accepts a
//! byte-identical keypair blob and issues a slot on the strength of it; a fleet
//! is one trust domain and the key is what defines membership. Enrolling on a
//! decoded beacon is therefore not a weaker admission than the pair route — it
//! is the same evidence, arriving over the radio instead of over HTTP.
//!
//! An auto-bound drone has no issued address to beacon on, and the radio
//! refuses slot 0 on a drone, so its bind gives it the first slot of the
//! default fleet (`ados_link_model::config::unissued_drone_fleet`): the
//! bind carries no fleet id either. Every ground receives on that slot beside
//! its registered ones (`ados_groundlink::wfb_rx::fleet_slots`), and a ground
//! on another fleet receives on the default fleet's first slot as well
//! (`ados_groundlink::wfb_rx::provisional_links`). Enrolment issues the
//! registry's own slot; the slot reconciler delivers it together with the
//! ground's fleet id (over the provisional uplink to a drone still on the
//! default fleet), and the drone's radio moves onto both once disarmed
//! (`crate::routes::radio_fleet_apply`). Two drones beaconing on the first
//! slot at once carry different device ids and are issued different slots.
//!
//! ## Shape
//!
//! A reconciler rather than a hook in the bind path, for the reason the bind
//! path cannot serve: the device id does not exist at bind time. It appears
//! when the peer starts beaconing, which may be well after the bind completed,
//! and again on every reboot. Restating the question cheaply on a tick covers
//! all of those without the bind FSM having to know anything about registries.
//!
//! Reading the sidecar rather than the presence cache is what keeps the
//! registry single-writer: the cache lives in-process in `ados-groundlink`,
//! while `ados-control` owns every write to `fleet.json`. Two processes
//! allocating into one file is the race the slot registry exists to prevent.

use std::path::Path;

use ados_groundlink::{is_valid_device_id, FleetRegistry, FLEET_MAX_SLOTS, FLEET_REGISTRY_PATH};
use ados_protocol::paths::run_dir;

use crate::linked_peers::{fresh_linked_peer_rows_in, now_unix_secs};

/// How often the ground station checks whether an audible peer is registered.
///
/// Deliberately unhurried. Enrolment is a per-boot event, not a per-second one,
/// and the cost of being late is one extra tick before a slot is issued — the
/// slot reconciler next door is what actually carries it to the aircraft, and it
/// restates until acknowledged. Matching the registry's own reconcile interval
/// keeps the two loops on one cadence.
pub const ENROLL_INTERVAL: std::time::Duration = ados_groundlink::FLEET_RECONCILE_INTERVAL;

/// The beacon role a fleet slot is issued for.
///
/// Slots address drones. The ground station has its own reserved link id and is
/// never allocated one, and a second ground station audible on the same key
/// must not consume a drone's slot — the table is only [`FLEET_MAX_SLOTS`]
/// deep, so admitting a non-drone would cost a real aircraft its address.
const DRONE_ROLE: &str = "drone";

/// Which audible peers are not yet registered.
///
/// Pure over its inputs, so the decision is testable without a radio, a sidecar
/// or a registry file — the same reason `gs_fleet_slot::decide_tick` is pure.
/// Returns device ids in the order given; `allocate` assigns the lowest free
/// slot, so ordering here decides only who gets the lower number when several
/// arrive together.
///
/// A peer is already registered when [`FleetRegistry::slot_of`] finds its exact
/// id. A node has one device id (`ados_protocol::identity`), which both the pair
/// route and the presence beacon carry, so a looser rule would only ever merge
/// two different aircraft: a short registered id like `drone-1` swallowing
/// `drone-10` and every later id that begins with it.
///
/// A removed drone that has not confirmed goes on beaconing. It is not a member
/// again for that: only a join or a pairing brings it back.
///
/// A beacon id that could not name a registry entry (see
/// [`ados_groundlink::is_valid_device_id`]) is never enrolled.
pub fn decide_enrollments(peers: &[(String, String)], registry: &FleetRegistry) -> Vec<String> {
    peers
        .iter()
        .filter(|(_, role)| role == DRONE_ROLE)
        .map(|(device_id, _)| device_id)
        .filter(|device_id| is_valid_device_id(device_id))
        .filter(|device_id| registry.slot_of(device_id).is_none())
        .filter(|device_id| !registry.is_reserved(device_id))
        .cloned()
        .collect()
}

/// Enrol every unregistered audible drone, returning the slots issued.
///
/// Persists once per tick rather than once per drone: the registry write is
/// atomic (temp file plus rename) and a tick that enrols three drones should
/// leave one complete generation on disk, not three.
///
/// A full fleet is not an error here. `allocate` returns `None` when all
/// [`FLEET_MAX_SLOTS`] are taken or reserved, and the honest response is to say so and
/// leave the registered drones alone — evicting one to make room would retune a
/// transmitter that may be airborne.
pub fn enrol_into(registry_path: &Path, peers: &[(String, String)]) -> Vec<(String, u8)> {
    // One writer at a time with the pair route and the slot release, which
    // allocate and release against the same file from request handlers.
    let _write = crate::routes::gs_wfb_pair::fleet_registry_write();
    let pending = {
        let registry = FleetRegistry::load(registry_path);
        decide_enrollments(peers, &registry)
    };
    if pending.is_empty() {
        return Vec::new();
    }

    let before = FleetRegistry::load(registry_path);
    let mut registry = before.clone();
    let mut issued = Vec::new();
    for device_id in pending {
        match registry.allocate(&device_id) {
            Some(slot) => issued.push((device_id, slot)),
            None => {
                tracing::warn!(
                    device_id = %device_id,
                    capacity = FLEET_MAX_SLOTS,
                    "fleet_enroll_declined_fleet_full"
                );
            }
        }
    }
    if issued.is_empty() {
        return Vec::new();
    }
    crate::routes::gs_fleet_select::keep_only_drone(registry_path, &before, &registry);
    if let Err(e) = registry.persist(registry_path) {
        // The slots are lost, not half-written — `persist` is atomic, so a
        // failure leaves the previous complete generation. Reported rather than
        // retried here because the next tick re-derives the same work from the
        // same beacons.
        tracing::error!(error = %e, "fleet_enroll_persist_failed");
        return Vec::new();
    }
    issued
}

/// Run the enrolment reconciler until the process exits. Ground-station profile
/// only; spawned once at startup beside the slot reconciler.
pub async fn run_enroll_reconciler() {
    let sidecar = run_dir().join("linked-peers.json");
    let registry_path = Path::new(FLEET_REGISTRY_PATH).to_path_buf();
    let mut tick = tokio::time::interval(ENROLL_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        crate::routes::gs_fleet_join::guard_hotspot().await;
        let peers: Vec<(String, String)> = fresh_linked_peer_rows_in(&sidecar, now_unix_secs())
            .into_iter()
            .map(|p| (p.device_id, p.role))
            .collect();
        if peers.is_empty() {
            continue;
        }
        // Blocking disk I/O (`FleetRegistry::persist` says so on the tin), so it
        // does not run directly on the reactor.
        let path = registry_path.clone();
        let issued = tokio::task::spawn_blocking(move || enrol_into(&path, &peers))
            .await
            .unwrap_or_default();
        for (device_id, slot) in issued {
            tracing::info!(device_id = %device_id, slot, "fleet_enrolled_from_beacon");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(device_id: &str, role: &str) -> (String, String) {
        (device_id.to_string(), role.to_string())
    }

    #[test]
    fn an_audible_unregistered_drone_is_enrolled() {
        let registry = FleetRegistry::default();
        assert_eq!(
            decide_enrollments(&[peer("drone-aa", "drone")], &registry),
            vec!["drone-aa".to_string()]
        );
    }

    #[test]
    fn a_registered_drone_is_left_alone() {
        // The idempotence that keeps a re-heard beacon from renumbering an
        // aircraft that may be flying.
        let mut registry = FleetRegistry::default();
        registry.allocate("drone-aa");
        assert!(decide_enrollments(&[peer("drone-aa", "drone")], &registry).is_empty());
    }

    #[test]
    fn a_removed_drone_that_still_beacons_is_not_enrolled_again() {
        let mut registry = FleetRegistry::default();
        registry.allocate("drone-aa");
        registry.reserve("drone-aa", "off", None);
        assert!(decide_enrollments(&[peer("drone-aa", "drone")], &registry).is_empty());
    }

    #[test]
    fn a_drone_the_pair_route_already_registered_is_not_enrolled_again() {
        // The pair route and the presence beacon carry the same id (the node's
        // one identity), so a beacon from a paired drone adds no second slot.
        let mut registry = FleetRegistry::default();
        registry.allocate("40bb1a5a4484");

        assert!(
            decide_enrollments(&[peer("40bb1a5a4484", "drone")], &registry).is_empty(),
            "an already-registered id is the same aircraft"
        );
    }

    #[test]
    fn an_id_sharing_a_registered_prefix_is_a_different_aircraft() {
        // One node has one id, so a shared prefix proves nothing; the other
        // aircraft is enrolled in its own slot.
        let mut registry = FleetRegistry::default();
        registry.allocate("40bb1a5a4484");

        assert_eq!(
            decide_enrollments(&[peer("40bb1a5a", "drone")], &registry),
            vec!["40bb1a5a".to_string()]
        );
    }

    #[test]
    fn two_genuinely_different_drones_are_both_enrolled() {
        // The guard must stay narrow. Unrelated ids share no prefix, and
        // suppressing a real second aircraft would cost it its address
        // entirely.
        let mut registry = FleetRegistry::default();
        registry.allocate("40bb1a5a");

        assert_eq!(
            decide_enrollments(&[peer("f6aa0aa41193", "drone")], &registry),
            vec!["f6aa0aa41193".to_string()]
        );
    }

    #[test]
    fn a_registered_id_that_merely_begins_another_does_not_hide_it() {
        // `drone-01` registered must not read `drone-010` or `drone-01abc`
        // as the same aircraft: those are different airframes, and treating
        // them as registered silently denied them a slot and a relay secret.
        let mut registry = FleetRegistry::default();
        registry.allocate("drone-01");
        assert_eq!(
            decide_enrollments(
                &[peer("drone-010", "drone"), peer("drone-01abc", "drone")],
                &registry
            ),
            vec!["drone-010".to_string(), "drone-01abc".to_string()]
        );
        // Nor does a short hex id that is not the 8-from-12 derivation.
        let mut registry = FleetRegistry::default();
        registry.allocate("40bb1a5a44");
        assert_eq!(
            decide_enrollments(&[peer("40bb1a5a4484", "drone")], &registry),
            vec!["40bb1a5a4484".to_string()]
        );
    }

    #[test]
    fn a_beacon_id_that_cannot_name_an_aircraft_is_not_enrolled() {
        let registry = FleetRegistry::default();
        let too_long = "a".repeat(33);
        for bad in [
            "",
            " ",
            "d",
            "drone-1",
            "drone 0001",
            "drone/0001",
            too_long.as_str(),
        ] {
            assert!(
                decide_enrollments(&[peer(bad, "drone")], &registry).is_empty(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_ground_station_peer_is_never_issued_a_slot() {
        // A second ground station audible on the same key would otherwise
        // consume a slot out of a table only FLEET_MAX_SLOTS deep, costing a
        // real aircraft its address.
        let registry = FleetRegistry::default();
        assert!(decide_enrollments(&[peer("gs-b", "gs")], &registry).is_empty());
    }

    #[test]
    fn enrolment_writes_a_registry_an_auto_bound_pair_would_never_have_had() {
        // The whole point: no pair route was called, and a slot exists anyway.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet.json");
        assert!(!path.exists(), "precondition: no registry yet");

        let issued = enrol_into(&path, &[peer("drone-aa", "drone")]);

        assert_eq!(issued, vec![("drone-aa".to_string(), 1)]);
        assert!(path.exists(), "the registry is now on disk");
        assert_eq!(FleetRegistry::load(&path).slot_of("drone-aa"), Some(1));
    }

    #[test]
    fn enrolment_mints_the_per_pair_relay_secret() {
        // The credential lives on the registry entry, so a fleet with no
        // registry has no secrets. This is the reason enrolment blocks the
        // relay-credential work rather than merely tidying a table.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet.json");
        enrol_into(&path, &[peer("drone-aa", "drone")]);

        let registry = FleetRegistry::load(&path);
        let entry = registry
            .slots()
            .find(|s| s.device_id == "drone-aa")
            .expect("registered");
        assert!(
            entry.relay_secret.is_some(),
            "an enrolled drone carries a per-pair relay secret"
        );
    }

    #[test]
    fn a_second_tick_over_the_same_beacon_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet.json");
        let peers = [peer("drone-aa", "drone")];

        enrol_into(&path, &peers);
        let after_first = std::fs::read(&path).unwrap();
        let issued_again = enrol_into(&path, &peers);

        assert!(issued_again.is_empty(), "no second issue");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            after_first,
            "and no rewrite, so the paired-at timestamp cannot drift"
        );
    }

    #[test]
    fn two_drones_take_distinct_slots() {
        // A shared slot is a shared channel_id, which thrashes both drones' FEC
        // decoders at about 1 Hz and presents as unexplained link loss.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet.json");

        let issued = enrol_into(
            &path,
            &[peer("drone-aa", "drone"), peer("drone-bb", "drone")],
        );

        let slots: Vec<u8> = issued.iter().map(|(_, s)| *s).collect();
        assert_eq!(slots, vec![1, 2]);
    }

    #[test]
    fn a_full_fleet_declines_rather_than_evicting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fleet.json");
        let existing: Vec<(String, String)> = (0..FLEET_MAX_SLOTS)
            .map(|i| peer(&format!("drone-{i:02}"), "drone"))
            .collect();
        enrol_into(&path, &existing);

        let issued = enrol_into(&path, &[peer("one-too-many", "drone")]);

        assert!(issued.is_empty(), "the newcomer is refused");
        let registry = FleetRegistry::load(&path);
        assert_eq!(registry.len(), FLEET_MAX_SLOTS as usize);
        assert_eq!(
            registry.slot_of("drone-00"),
            Some(1),
            "and no registered drone was evicted to make room"
        );
    }
}
