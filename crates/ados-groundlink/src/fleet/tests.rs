use super::*;

fn tmpdir() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().to_path_buf();
    (dir, d)
}

#[cfg(unix)]
#[test]
fn the_persisted_registry_is_not_world_readable() {
    // It landed 0644 because the mode was never set. The registry records
    // who is paired with whom, and is where per-device relay credentials
    // are due to live.
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, dir) = tmpdir();
    let path = dir.join("fleet.json");
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a");
    reg.persist(&path).unwrap();

    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the fleet registry must not be world-readable");
}

#[test]
fn a_corrupt_registry_is_quarantined_rather_than_overwritten() {
    // Starting empty on a parse failure is right — a corrupt registry must
    // not wedge the ground station into refusing every pair — but the next
    // persist then rewrote the file, so every drone's slot was gone and
    // those slots were free to reissue to different devices. Two drones on
    // one slot share a channel_id and thrash each other's FEC decoder,
    // which is the exact failure this registry exists to prevent.
    let (_tmp, dir) = tmpdir();
    let path = dir.join("fleet.json");
    std::fs::write(&path, b"{ this is not json").unwrap();

    let reg = FleetRegistry::load(&path);
    assert!(reg.is_empty(), "a corrupt registry starts empty");

    let quarantined = dir.join("fleet.json.corrupt");
    assert!(
        quarantined.exists(),
        "the unreadable registry must be kept, not left to be overwritten"
    );
    assert_eq!(
        std::fs::read(&quarantined).unwrap(),
        b"{ this is not json",
        "the quarantined copy must be the original bytes"
    );
    assert!(
        !path.exists(),
        "the corrupt file is moved aside, not copied"
    );
}

#[test]
fn repeated_corruption_never_clobbers_an_earlier_quarantine() {
    // Repeated corruption is exactly when the OLDEST copy is most likely to
    // still hold the real assignments.
    let (_tmp, dir) = tmpdir();
    let path = dir.join("fleet.json");

    std::fs::write(&path, b"first corrupt").unwrap();
    let _ = FleetRegistry::load(&path);
    std::fs::write(&path, b"second corrupt").unwrap();
    let _ = FleetRegistry::load(&path);

    assert_eq!(
        std::fs::read(dir.join("fleet.json.corrupt")).unwrap(),
        b"first corrupt",
        "the first quarantine must survive the second"
    );
    assert_eq!(
        std::fs::read(dir.join("fleet.json.corrupt.1")).unwrap(),
        b"second corrupt"
    );
}

#[test]
fn a_valid_registry_is_never_quarantined() {
    let (_tmp, dir) = tmpdir();
    let path = dir.join("fleet.json");
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a");
    reg.persist(&path).unwrap();

    let back = FleetRegistry::load(&path);
    assert_eq!(back.len(), 1);
    assert!(path.exists(), "a good registry stays where it was");
    assert!(!dir.join("fleet.json.corrupt").exists());
}

#[test]
fn a_missing_registry_is_the_pre_pair_state_not_a_corruption() {
    let (_tmp, dir) = tmpdir();
    let reg = FleetRegistry::load(&dir.join("fleet.json"));
    assert!(reg.is_empty());
    assert!(!dir.join("fleet.json.corrupt").exists());
}

#[test]
fn allocation_hands_out_the_lowest_free_slot_from_one() {
    // Slot 0 is the ground station and is never issued to a drone; the first
    // drone must land on 1, not 0, or it keys its transmitters onto the
    // shared uplink channel_id.
    let mut reg = FleetRegistry::default();
    assert_eq!(reg.allocate("drone-a"), Some(1));
    assert_eq!(reg.allocate("drone-b"), Some(2));
    assert_eq!(reg.allocate("drone-c"), Some(3));
    let slots: Vec<u8> = reg.slots().map(|s| s.slot).collect();
    assert_eq!(slots, vec![1, 2, 3]);
}

#[test]
fn allocation_is_idempotent_by_device_id() {
    // A re-pair must return the SAME slot: renumbering silently retunes a
    // flying drone's transmitters onto a different channel_id.
    let mut reg = FleetRegistry::default();
    let first = reg.allocate("drone-a").unwrap();
    reg.allocate("drone-b").unwrap();
    let again = reg.allocate("drone-a").unwrap();
    assert_eq!(first, again);
    assert_eq!(reg.len(), 2, "a re-pair must not add a second registration");
}

#[test]
fn each_drone_gets_its_own_relay_secret() {
    // Per PAIR, not per fleet: a shared secret would have the same holder
    // set as the radio key it is meant to improve on, so one drone could
    // impersonate the ground station to another.
    let mut r = FleetRegistry::default();
    r.allocate("aaaa");
    r.allocate("bbbb");
    let a = r
        .slots()
        .find(|s| s.device_id == "aaaa")
        .unwrap()
        .relay_secret
        .clone();
    let b = r
        .slots()
        .find(|s| s.device_id == "bbbb")
        .unwrap()
        .relay_secret
        .clone();
    assert!(a.is_some() && b.is_some());
    assert_ne!(a, b, "two drones must not share a relay secret");
}

#[test]
fn a_relay_secret_is_never_empty_or_short() {
    // An empty or truncated value would look like a credential on every
    // surface that reports one, while authenticating nothing.
    let mut r = FleetRegistry::default();
    r.allocate("aaaa");
    let secret = r.slots().next().unwrap().relay_secret.clone().unwrap();
    assert_eq!(
        secret.len(),
        ados_protocol::relay_ticket::RELAY_SECRET_LEN * 2,
        "hex of {} bytes",
        ados_protocol::relay_ticket::RELAY_SECRET_LEN
    );
    assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn re_pairing_does_not_re_key_a_drone() {
    // allocate() is idempotent by device id. Issuing a fresh secret on
    // re-pair would silently invalidate the one the drone already holds,
    // and it may be airborne.
    let mut r = FleetRegistry::default();
    r.allocate("aaaa");
    let first = r.slots().next().unwrap().relay_secret.clone();
    r.allocate("aaaa");
    let second = r.slots().next().unwrap().relay_secret.clone();
    assert_eq!(first, second);
}

#[test]
fn a_relay_secret_survives_persist_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    let mut r = FleetRegistry::default();
    r.allocate("aaaa");
    r.persist(&path).unwrap();
    let loaded = FleetRegistry::load(&path);
    assert_eq!(
        loaded.slots().next().unwrap().relay_secret,
        r.slots().next().unwrap().relay_secret
    );
}

#[test]
fn a_registry_written_before_the_field_existed_still_loads() {
    // The field is optional so an existing fleet survives the upgrade
    // rather than the whole registry failing to parse.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    std::fs::write(
        &path,
        r#"{"1":{"slot":1,"device_id":"aaaa","paired_at_ms":123}}"#,
    )
    .unwrap();
    let loaded = FleetRegistry::load(&path);
    let slot = loaded.slots().next().unwrap();
    assert_eq!(slot.device_id, "aaaa");
    assert_eq!(slot.relay_secret, None);
}

#[test]
fn re_pair_keeps_the_original_paired_at_ms() {
    // paired_at_ms records when the slot was ISSUED. If a re-pair rewrote it,
    // an idempotent re-pair would be indistinguishable from a fresh one.
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a").unwrap();
    let issued = reg.slots().next().unwrap().paired_at_ms;
    reg.allocate("drone-a").unwrap();
    assert_eq!(reg.slots().next().unwrap().paired_at_ms, issued);
}

#[test]
fn release_frees_the_slot_for_reuse() {
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a").unwrap();
    reg.allocate("drone-b").unwrap();
    reg.allocate("drone-c").unwrap();
    assert!(reg.release("drone-b"));
    assert_eq!(reg.slot_of("drone-b"), None);
    // The freed middle slot is reused before the table grows.
    assert_eq!(reg.allocate("drone-d"), Some(2));
    assert_eq!(reg.len(), 3);
}

#[test]
fn releasing_an_unregistered_device_is_a_no_op() {
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a").unwrap();
    assert!(!reg.release("drone-nobody"));
    assert_eq!(reg.len(), 1);
}

#[test]
fn a_shared_prefix_is_a_different_aircraft() {
    // One node has one id. A prefix of a registered id must never resolve
    // to its slot: that would bind a command to the wrong airframe.
    let mut r = FleetRegistry::default();
    let slot = r.allocate("f6aa0aa41193").unwrap();
    assert_eq!(r.slot_of("f6aa0aa41193"), Some(slot));
    assert_eq!(r.slot_of("f6aa0aa4"), None);
    assert_ne!(r.allocate("f6aa0aa4"), Some(slot));
}

#[test]
fn an_empty_id_matches_nothing() {
    // An absent id is not a wildcard.
    let mut r = FleetRegistry::default();
    r.allocate("f6aa0aa41193");
    assert_eq!(r.slot_of(""), None);
    assert_eq!(r.slot_of("   "), None);
}

#[test]
fn a_full_registry_refuses_a_new_device_but_still_serves_a_known_one() {
    let mut reg = FleetRegistry::default();
    for i in 1..=FLEET_MAX_SLOTS {
        assert_eq!(reg.allocate(&format!("drone-{i}")), Some(i));
    }
    // Full: a new device gets None rather than evicting a registered drone.
    assert_eq!(reg.allocate("drone-25"), None);
    // A known device still resolves — a full fleet must not break re-pairs.
    assert_eq!(reg.allocate("drone-7"), Some(7));
    assert_eq!(reg.len(), FLEET_MAX_SLOTS as usize);
}

#[test]
fn persist_then_load_round_trips_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a").unwrap();
    reg.allocate("drone-b").unwrap();
    reg.persist(&path).unwrap();

    let loaded = FleetRegistry::load(&path);
    assert_eq!(loaded, reg);
    assert_eq!(loaded.slot_of("drone-b"), Some(2));
    // The temp sibling must not survive the rename.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn persist_creates_the_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state/ados/fleet.json");
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a").unwrap();
    reg.persist(&path).unwrap();
    assert!(path.exists());
}

#[test]
fn a_present_day_timestamp_survives_the_json_round_trip_bit_for_bit() {
    // Regression. `paired_at` used to be fractional unix seconds from
    // `Duration::as_secs_f64()`. At a present-day epoch (~1.79e9) the f64 ULP
    // is about 2.4e-7, so a nanosecond-derived value is not representable and
    // did not reliably survive serialization: roughly one run in three lost
    // 1 ULP, which broke `FleetRegistry`'s own `PartialEq` after
    // `persist` + `load` and made the failure look like flaky infrastructure
    // rather than a representation bug.
    //
    // Integer milliseconds are exact in f64 and in JSON, so the round trip is
    // lossless by construction. Every millisecond across a full second is
    // checked, because the old failure depended on the low digits.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    let base_ms: u64 = 1_785_251_808_084;
    for offset in 0..1000 {
        let mut reg = FleetRegistry::default();
        reg.allocate("drone-a").unwrap();
        // Overwrite the clock-derived value with a known one.
        let stamped = base_ms + offset;
        reg.by_slot.get_mut(&1).unwrap().paired_at_ms = stamped;
        reg.persist(&path).unwrap();

        let loaded = FleetRegistry::load(&path);
        assert_eq!(
            loaded.slots().next().unwrap().paired_at_ms,
            stamped,
            "timestamp {stamped} did not round-trip"
        );
        assert_eq!(loaded, reg, "registry equality broke at {stamped}");
    }
}

#[test]
fn the_issued_timestamp_is_whole_milliseconds() {
    // A fractional value here would reintroduce the round-trip loss above, so
    // the type is the guard: `u64` cannot carry a fraction. This pins that the
    // clock helper feeds it a plausible present-day millisecond value rather
    // than seconds, which would silently date every pair to 1970.
    let mut reg = FleetRegistry::default();
    reg.allocate("drone-a").unwrap();
    let ms = reg.slots().next().unwrap().paired_at_ms;
    // Sanity band: after 2020-01-01 and before 2100-01-01, in MILLISECONDS.
    assert!(
        ms > 1_577_836_800_000 && ms < 4_102_444_800_000,
        "paired_at_ms {ms} is not a present-day millisecond timestamp"
    );
}

#[test]
fn a_missing_or_corrupt_file_loads_empty() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("absent.json");
    assert!(FleetRegistry::load(&missing).is_empty());

    let corrupt = dir.path().join("corrupt.json");
    std::fs::write(&corrupt, b"{not json at all").unwrap();
    assert!(
        FleetRegistry::load(&corrupt).is_empty(),
        "a corrupt registry must not wedge the ground station"
    );
}

#[test]
fn the_persisted_form_is_a_slot_keyed_object() {
    // The on-disk shape is read by the pair-status route and by an operator
    // debugging a fleet; pin it so a serde change cannot silently reshape it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    let mut reg = FleetRegistry::default();
    reg.allocate("ados-abc123").unwrap();
    reg.persist(&path).unwrap();

    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["1"]["slot"], 1);
    assert_eq!(v["1"]["device_id"], "ados-abc123");
    assert!(v["1"]["paired_at_ms"].as_u64().unwrap() > 0);
}
