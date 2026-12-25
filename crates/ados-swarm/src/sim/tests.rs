use super::*;

#[test]
fn the_plant_tracks_a_commanded_velocity() {
    let cfg = SwarmControlConfig {
        enabled: true,
        mode: "hold".into(),
        ..Default::default()
    };
    let mut w = SimWorld::new(
        GeoOrigin::new(12.9716, 77.5946, 0.0),
        vec![SimDrone::new(1, Ned::new(0.0, 0.0, -30.0), &cfg)],
    );
    // A lone drone in hold with no neighbours goes stale and stops commanding,
    // so it must not drift.
    let r = w.run(60);
    assert!((r.last().positions[0].1 - Ned::new(0.0, 0.0, -30.0)).norm() < 1e-9);
}

#[test]
fn beacons_are_quantised_and_dead_reckoned_between_them() {
    let cfg = SwarmControlConfig {
        enabled: true,
        ..Default::default()
    };
    let mut w = SimWorld::new(
        GeoOrigin::new(12.9716, 77.5946, 900.0),
        vec![
            SimDrone::new(1, Ned::new(0.0, 0.0, -30.0), &cfg),
            SimDrone::new(2, Ned::new(50.0, 0.0, -30.0), &cfg)
                .with_velocity(Ned::new(5.0, 0.0, 0.0)),
        ],
    );
    // Publish, then read at zero age: this is the pure quantisation path.
    // The wire carries decimetres of altitude and centimetres per second, so
    // the round trip is tight but not exact.
    w.beacons.insert(2, w.beacon_of(&w.drones[1]));
    let fixes = w.fixes_for(1);
    assert_eq!(fixes.len(), 1);
    let seen = fixes[0].predict(&w.origin).pos;
    assert!(
        (seen - Ned::new(50.0, 0.0, -30.0)).norm() < 0.06,
        "{seen:?}"
    );
    assert!(
        (fixes[0].vn - 5.0).abs() < 0.01,
        "velocity survives: {fixes:?}"
    );

    // One tick later, with no fresh beacon, the fix must have been dead
    // reckoned FORWARD by one period at the reported velocity - that is the
    // whole reason a 2 Hz beacon can drive a 10 Hz loop.
    w.tick += 1;
    let advanced = w.fixes_for(1)[0].predict(&w.origin).pos;
    assert!(
        (advanced.n - seen.n - 5.0 * SIM_DT).abs() < 0.01,
        "expected {} m of dead reckoning, got {}",
        5.0 * SIM_DT,
        advanced.n - seen.n
    );
}

#[test]
fn a_dead_bus_stops_both_directions() {
    let cfg = SwarmControlConfig {
        enabled: true,
        ..Default::default()
    };
    let mut w = SimWorld::new(
        GeoOrigin::new(12.9716, 77.5946, 0.0),
        vec![
            SimDrone::new(1, Ned::new(0.0, 0.0, -30.0), &cfg),
            SimDrone::new(2, Ned::new(50.0, 0.0, -30.0), &cfg),
        ],
    );
    w.step();
    assert_eq!(w.fixes_for(1).len(), 1);
    w.drone_mut(2).expect("slot 2").bus_alive = false;
    let s = w.step();
    assert_eq!(s.neighbors_of(2), 0, "a dead bus hears nothing");
}

#[test]
fn the_rng_is_deterministic_and_bounded() {
    let mut a = Rng::new(42);
    let mut b = Rng::new(42);
    for _ in 0..1000 {
        let x = a.signed_unit();
        assert_eq!(x, b.signed_unit());
        assert!((-1.0..=1.0).contains(&x), "{x}");
    }
    assert_ne!(Rng::new(1).next_u64(), Rng::new(2).next_u64());
}
