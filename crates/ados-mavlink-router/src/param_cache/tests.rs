use super::*;

#[test]
fn set_get_and_count() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = ParamCache::new(dir.path().join("params.json"));
    assert_eq!(c.count(), 0);
    c.set("WPNAV_SPEED", 500.0, 9);
    c.set("ATC_RAT_RLL_P", 0.135, 9);
    assert_eq!(c.count(), 2);
    assert_eq!(c.get("WPNAV_SPEED"), Some(500.0));
    assert_eq!(c.get("MISSING"), None);
}

#[test]
fn generation_starts_at_zero_and_counts_only_real_changes() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = ParamCache::new(dir.path().join("params.json"));
    assert_eq!(c.generation(), 0, "a fresh cache has seen no change");

    // A new name is a change.
    assert!(c.set("WPNAV_SPEED", 500.0, 9));
    assert_eq!(c.generation(), 1);

    // The FC re-announcing the value already cached is NOT a change. This is
    // the case that matters: a PARAM_REQUEST_LIST sweep re-sends every
    // parameter, and bumping the counter for each would make every consumer
    // refetch the whole map on every sweep.
    assert!(!c.set("WPNAV_SPEED", 500.0, 9));
    assert!(!c.set("WPNAV_SPEED", 500.0, 9));
    assert_eq!(c.generation(), 1, "an identical write must not bump");

    // A different value is a change.
    assert!(c.set("WPNAV_SPEED", 750.0, 9));
    assert_eq!(c.generation(), 2);

    // So is the same value under a different declared type: the on-disk cache
    // records `param_type`, so a consumer that refetched would see a
    // different document.
    assert!(c.set("WPNAV_SPEED", 750.0, 6));
    assert_eq!(c.generation(), 3);

    // A second name is its own change.
    assert!(c.set("ATC_RAT_RLL_P", 0.135, 9));
    assert_eq!(c.generation(), 4);
}

#[test]
fn generation_is_not_persisted_and_load_does_not_bump_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("params.json");
    {
        let mut c = ParamCache::new(&path);
        c.set("FOO", 1.5, 9);
        c.set("BAR", -2.0, 6);
        assert_eq!(c.generation(), 2);
        c.save().unwrap();
    }
    // A restart reads the values back but starts the counter at 0, which
    // reads as a mismatch to every consumer and costs one refetch — the
    // correct behaviour, since a restart may have lost cache entries.
    let mut reloaded = ParamCache::new(&path);
    reloaded.load().unwrap();
    assert_eq!(reloaded.count(), 2);
    assert_eq!(reloaded.generation(), 0);
}

#[test]
fn a_nan_value_does_not_bump_the_generation_on_every_write() {
    // `NaN != NaN` under PartialEq, so a naive comparison would report a
    // change on every re-announcement of a NaN parameter and hold every
    // consumer in a permanent refetch loop.
    let dir = tempfile::tempdir().unwrap();
    let mut c = ParamCache::new(dir.path().join("params.json"));
    assert!(c.set("BROKEN", f64::NAN, 9));
    assert_eq!(c.generation(), 1);
    assert!(!c.set("BROKEN", f64::NAN, 9));
    assert_eq!(c.generation(), 1);
}

#[test]
fn save_then_load_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("params.json");
    {
        let mut c = ParamCache::new(&path);
        c.set("FOO", 1.5, 9);
        c.set("BAR", -2.0, 6);
        c.save().unwrap();
    }
    let mut c2 = ParamCache::new(&path);
    c2.load().unwrap();
    assert_eq!(c2.count(), 2);
    assert_eq!(c2.get("FOO"), Some(1.5));
    assert_eq!(c2.get("BAR"), Some(-2.0));
}

#[test]
fn load_missing_file_is_empty_not_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = ParamCache::new(dir.path().join("does-not-exist.json"));
    c.load().unwrap();
    assert_eq!(c.count(), 0);
}

#[test]
fn load_corrupt_file_starts_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("params.json");
    std::fs::write(&path, b"{ this is not json").unwrap();
    let mut c = ParamCache::new(&path);
    c.load().unwrap();
    assert_eq!(c.count(), 0);
}

#[test]
fn save_creates_parent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a/b/c/params.json");
    let mut c = ParamCache::new(&nested);
    c.set("X", 1.0, 9);
    c.save().unwrap();
    assert!(nested.exists());
}

#[test]
fn serialize_then_write_atomic_matches_save_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/params.json");
    let mut c = ParamCache::new(&path);
    c.set("FOO", 1.5, 9);
    c.set("BAR", -2.0, 6);

    // The off-reactor split (serialize under the lock, write later) must
    // produce a file equivalent to the synchronous save() path.
    let body = c.serialize().unwrap();
    write_atomic(&path, &body).unwrap();
    assert!(path.exists(), "write_atomic creates the parent dir");

    let mut reloaded = ParamCache::new(&path);
    reloaded.load().unwrap();
    assert_eq!(reloaded.count(), 2);
    assert_eq!(reloaded.get("FOO"), Some(1.5));
    assert_eq!(reloaded.get("BAR"), Some(-2.0));
}

#[test]
fn path_accessor_returns_backing_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("params.json");
    let c = ParamCache::new(&path);
    assert_eq!(c.path(), path.as_path());
}

const COPTER: FcIdentity = FcIdentity {
    system_id: 1,
    autopilot: 3,
    vehicle_type: 2,
};
const PLANE: FcIdentity = FcIdentity {
    system_id: 1,
    autopilot: 3,
    vehicle_type: 1,
};

/// Record a parameter the way a sweep delivers it: value plus its slot.
fn fetch(c: &mut ParamCache, name: &str, index: u16, count: u16) -> usize {
    c.set(name, 1.0, 9);
    c.note_fetched(name, index, count)
}

#[test]
fn a_different_flight_controller_clears_the_cache_and_persists_its_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("params.json");
    {
        let mut c = ParamCache::new(&path);
        assert!(c.adopt_fc(COPTER), "a first identity is recorded");
        c.set("ACRO_TRAINER", 2.0, 2);
        c.save().unwrap();
        write_atomic(&c.fc_path(), &c.serialize_fc().unwrap()).unwrap();
    }
    // The same FC after a restart keeps its cache.
    let mut c = ParamCache::new(&path);
    c.load().unwrap();
    assert!(!c.adopt_fc(COPTER));
    assert_eq!(c.get("ACRO_TRAINER"), Some(2.0));
    // A different vehicle on the same port drops every cached name.
    let generation = c.generation();
    assert!(c.adopt_fc(PLANE));
    assert_eq!(c.count(), 0);
    assert!(c.generation() > generation, "consumers must refetch");
}

#[test]
fn a_cache_of_unknown_origin_is_cleared_at_the_first_identity() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = ParamCache::new(dir.path().join("params.json"));
    c.set("ACRO_TRAINER", 2.0, 2);
    assert!(c.adopt_fc(PLANE));
    assert_eq!(c.count(), 0);
}

#[test]
fn a_complete_fetch_prunes_names_the_fc_no_longer_has() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = ParamCache::new(dir.path().join("params.json"));
    c.set("STALE", 1.0, 9);
    assert_eq!(fetch(&mut c, "A", 0, 3), 0);
    assert_eq!(fetch(&mut c, "B", 1, 3), 0);
    // A PARAM_SET echo carries no slot and does not count toward completion.
    assert_eq!(c.note_fetched("A", u16::MAX, 3), 0);
    assert_eq!(c.get("STALE"), Some(1.0));
    let generation = c.generation();
    assert_eq!(fetch(&mut c, "C", 2, 3), 1);
    assert_eq!(c.get("STALE"), None);
    assert_eq!(c.count(), 3);
    assert!(c.generation() > generation);
}

#[test]
fn a_partial_fetch_never_prunes() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = ParamCache::new(dir.path().join("params.json"));
    c.set("STALE", 1.0, 9);
    // Two of three slots, one delivered twice: still incomplete.
    fetch(&mut c, "A", 0, 3);
    fetch(&mut c, "A", 0, 3);
    fetch(&mut c, "B", 1, 3);
    // A count change starts the tally afresh, so slots from the old count
    // never complete the new one.
    assert_eq!(fetch(&mut c, "C", 2, 4), 0);
    assert_eq!(fetch(&mut c, "D", 3, 4), 0);
    assert_eq!(c.get("STALE"), Some(1.0));
    assert_eq!(c.count(), 5);
}

#[test]
fn the_default_cache_is_the_file_the_control_front_reads() {
    // Writer and reader resolve through the one shared helper, so a relocated
    // state dir (`ADOS_PARAMS_JSON`) moves both.
    assert_eq!(
        ParamCache::default_path().path,
        ados_protocol::state_paths::params_json()
    );
}
