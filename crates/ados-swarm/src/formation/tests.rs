use super::*;
use crate::separation::min_pairwise_distance;

const SPACING: f64 = 10.0;
const SIZES: [usize; 4] = [1, 2, 7, 24];

fn slots(n: usize) -> Vec<u8> {
    (1..=n as u8).collect()
}

fn stations(f: &Formation) -> Vec<Ned> {
    f.offsets
        .values()
        .map(|o| Ned::new(o[0] as f64, o[1] as f64, o[2] as f64))
        .collect()
}

#[test]
fn every_built_in_is_valid_for_every_fleet_size() {
    for name in FormationName::ALL {
        for n in SIZES {
            let s = slots(n);
            let f = Formation::built_in(name, &s, SPACING);
            assert_eq!(f.name, name.as_wire());
            // Covers exactly the registered slot set - no hole, no extra.
            assert_eq!(f.offsets.len(), n, "{name:?} n={n}");
            for slot in &s {
                let st = f
                    .station(*slot)
                    .unwrap_or_else(|| panic!("{name:?} n={n} slot {slot}"));
                assert!(st.is_finite(), "{name:?} n={n} slot {slot} -> {st:?}");
            }
            let ps = stations(&f);
            // Centroid at the origin, so a complete fleet's anchor is its centroid.
            let mut c = Ned::ZERO;
            for p in &ps {
                c = c + *p;
            }
            assert!(
                c.scale(1.0 / n as f64).norm() < 1e-6,
                "{name:?} n={n} centroid {:?}",
                c.scale(1.0 / n as f64)
            );
            // No two stations closer than the commanded spacing, so a formed
            // fleet is never inside the separation layer's soft radius.
            if let Some(min) = min_pairwise_distance(&ps) {
                assert!(
                    min >= SPACING * 0.999,
                    "{name:?} n={n} packs stations {min} m apart"
                );
            }
        }
    }
}

#[test]
fn shapes_are_the_shapes_their_names_claim() {
    let s = slots(4);
    let line = Formation::built_in(FormationName::Line, &s, SPACING);
    for p in stations(&line) {
        assert!(p.n.abs() < 1e-9, "line is abreast, not staggered: {p:?}");
    }
    let column = Formation::built_in(FormationName::Column, &s, SPACING);
    for p in stations(&column) {
        assert!(p.e.abs() < 1e-9, "column is single file: {p:?}");
    }
    // The lowest slot leads a column.
    assert!(column.station(1).unwrap().n > column.station(4).unwrap().n);

    let wedge = Formation::built_in(FormationName::Wedge, &s, SPACING);
    // Apex is the lowest slot and is the furthest forward.
    let apex = wedge.station(1).unwrap();
    for slot in 2..=4u8 {
        assert!(
            wedge.station(slot).unwrap().n < apex.n,
            "slot {slot} ahead of the apex"
        );
    }
    // Arms straddle the centreline.
    assert!(wedge.station(2).unwrap().e * wedge.station(3).unwrap().e < 0.0);

    let circle = Formation::built_in(FormationName::Circle, &s, SPACING);
    let radii: Vec<f64> = stations(&circle).iter().map(|p| p.norm()).collect();
    for r in &radii {
        assert!(
            (r - radii[0]).abs() < 1e-9,
            "circle radii differ: {radii:?}"
        );
    }
}

#[test]
fn circle_spacing_holds_at_the_small_sizes_a_naive_radius_breaks() {
    // spacing * n / 2pi gives 0.318 * spacing radius at n = 2, i.e. adjacent
    // stations 0.64 spacing apart. The chord-derived radius gives exactly
    // spacing at every n.
    for n in [2usize, 3, 7, 24] {
        let f = Formation::built_in(FormationName::Circle, &slots(n), SPACING);
        let ps = stations(&f);
        let min = min_pairwise_distance(&ps).expect("n >= 2");
        // The table stores f32 metres, so at a 38 m radius (n = 24) the
        // representable resolution is a few micrometres. A millimetre is
        // tighter than any real formation cares about and still catches a
        // wrong radius formula by three orders of magnitude.
        assert!((min - SPACING).abs() < 1e-3, "n={n} adjacent chord {min}");
    }
}

#[test]
fn grid_is_ceil_sqrt_wide() {
    assert_eq!(grid_columns(1), 1);
    assert_eq!(grid_columns(2), 2);
    assert_eq!(grid_columns(4), 2);
    assert_eq!(grid_columns(7), 3);
    assert_eq!(grid_columns(24), 5);
    let f = Formation::built_in(FormationName::Grid, &slots(7), SPACING);
    let easts: std::collections::BTreeSet<i64> = stations(&f)
        .iter()
        .map(|p| (p.e / SPACING).round() as i64)
        .collect();
    assert_eq!(easts.len(), 3, "three columns for n=7");
}

#[test]
fn a_sparse_slot_set_is_honoured_verbatim() {
    // Slots 3, 11 and 19 - what a fleet looks like after two drones are
    // released. A generator keyed on slot number rather than rank would put
    // station 19 nineteen spacings out.
    let f = Formation::built_in(FormationName::Line, &[19, 3, 11], SPACING);
    assert_eq!(
        f.offsets.keys().copied().collect::<Vec<_>>(),
        vec![3, 11, 19]
    );
    let ps = stations(&f);
    assert!((min_pairwise_distance(&ps).unwrap() - SPACING).abs() < 1e-9);
    assert_eq!(f.station(7), None, "unregistered slot has no station");
}

#[test]
fn duplicate_slots_collapse_and_bad_spacing_falls_back() {
    let f = Formation::built_in(FormationName::Grid, &[4, 4, 2, 2], f64::NAN);
    assert_eq!(f.offsets.len(), 2);
    let min = min_pairwise_distance(&stations(&f)).unwrap();
    assert!((min - DEFAULT_SPACING_M).abs() < 1e-9, "{min}");
    assert_eq!(
        Formation::built_in(FormationName::Line, &[1, 2], -5.0)
            .station(1)
            .unwrap()
            .e,
        -DEFAULT_SPACING_M / 2.0
    );
}

#[test]
fn wire_names_are_exactly_the_five_the_ui_offers() {
    let wire: Vec<&str> = FormationName::ALL.iter().map(|n| n.as_wire()).collect();
    assert_eq!(wire, vec!["line", "column", "wedge", "grid", "circle"]);
    for n in FormationName::ALL {
        assert_eq!(FormationName::from_wire(n.as_wire()), n);
        assert_eq!(FormationName::from_wire(&n.as_wire().to_uppercase()), n);
    }
    assert_eq!(FormationName::from_wire("  wedge "), FormationName::Wedge);
    assert_eq!(FormationName::from_wire("diamond"), FormationName::Line);
    assert_eq!(FormationName::from_wire(""), FormationName::Line);
}

fn member(slot: u8, pos: Ned) -> NeighborState {
    NeighborState::new(slot, pos, Ned::ZERO, 0)
}

fn anchor(f: &Formation, own_slot: u8, members: &[NeighborState]) -> Ned {
    anchor_position(f, f.station(own_slot).expect("own station"), members)
}

#[test]
fn a_complete_fleets_anchor_is_its_centroid() {
    let f = Formation::built_in(FormationName::Line, &[1, 2, 3], SPACING);
    let ns = [
        member(2, Ned::new(30.0, 0.0, 0.0)),
        member(3, Ned::new(0.0, 30.0, 0.0)),
    ];
    let c = anchor(&f, 1, &ns);
    assert!(
        (c.n - 10.0).abs() < 1e-6 && (c.e - 10.0).abs() < 1e-6,
        "{c:?}"
    );
}

/// Slot 2 of three is not heard. The two that are must still agree on one
/// anchor and settle, wherever the missing station lies in the table.
#[test]
fn a_missing_member_leaves_no_drift() {
    let f = Formation::built_in(FormationName::Wedge, &[1, 2, 3], SPACING);
    let (p1, p3) = (Ned::new(0.0, 0.0, 0.0), Ned::new(-4.0, 13.0, 1.0));
    let c1 = command(&f, 1, &[member(3, p3 - p1)], None, 1.0, 100.0).unwrap();
    let c3 = command(&f, 3, &[member(1, p1 - p3)], None, 1.0, 100.0).unwrap();
    assert!(
        (c1 + c3).norm() < 1e-6,
        "the pair as a whole moves: {c1:?} {c3:?}"
    );
    assert!(c1.norm() > 0.1, "while each closes on its station");
}

#[test]
fn a_fix_outside_the_gate_leaves_the_anchor_exactly_where_it_was() {
    // The no-fix placeholder position, as the local frame sees it: a real
    // geodetic point thousands of kilometres away. Averaged in, it would put
    // the anchor half a continent north and saturate the command.
    let f = Formation::built_in(FormationName::Line, &[1, 2, 3], SPACING);
    let bogus = member(3, Ned::new(8.5e6, -1.4e6, 0.0));
    let real = member(2, Ned::new(30.0, 0.0, 0.0));
    assert_eq!(anchor(&f, 1, &[real, bogus]), anchor(&f, 1, &[real]));
}

/// The group travels to its goal at one velocity, whatever each member's
/// place in it, so a formation on station keeps its shape on the way.
#[test]
fn every_member_travels_to_the_goal_at_the_same_velocity() {
    let f = Formation::built_in(FormationName::Column, &[1, 2, 3], SPACING);
    let at = |s: u8| f.station(s).unwrap();
    let goal = Ned::new(400.0, -80.0, -12.0);
    let cmd = |own: u8| {
        let ns: Vec<_> = (1..=3)
            .filter(|s| *s != own)
            .map(|s| member(s, at(s) - at(own)))
            .collect();
        command(&f, own, &ns, Some(goal - at(own)), FORMATION_GAIN, 2.5).unwrap()
    };
    for own in 1..=3 {
        assert!((cmd(own) - cmd(1)).norm() < 1e-6);
    }
    assert!((cmd(1).norm() - 2.5 * TRAVEL_SHARE).abs() < 1e-6);
    // At the goal the group stops.
    let alone = command(&f, 2, &[], Some(Ned::ZERO - at(2)), 1.0, 2.5).unwrap();
    assert!(alone.norm() < 1e-9, "{alone:?}");
}

#[test]
fn the_table_hash_separates_every_input_and_is_never_zero() {
    let slots: SlotSet = [1u8, 2, 3].into_iter().collect();
    let base = table_hash(SwarmMode::Formation, FormationName::Line, 10.0, slots, 7);
    assert_ne!(base, 0);
    let two: SlotSet = [1u8, 2].into_iter().collect();
    for other in [
        table_hash(SwarmMode::Flocking, FormationName::Line, 10.0, slots, 7),
        table_hash(SwarmMode::Formation, FormationName::Column, 10.0, slots, 7),
        table_hash(SwarmMode::Formation, FormationName::Line, 11.0, slots, 7),
        table_hash(SwarmMode::Formation, FormationName::Line, 10.0, two, 7),
        table_hash(SwarmMode::Formation, FormationName::Line, 10.0, slots, 8),
    ] {
        assert_ne!(other, base);
    }
    assert_eq!(
        table_hash(SwarmMode::Formation, FormationName::Line, 10.0, slots, 7),
        base
    );
}

#[test]
fn formation_codes_round_trip_and_an_unknown_one_is_refused() {
    for n in FormationName::ALL {
        assert_eq!(FormationName::from_code(n.as_code()), Some(n));
    }
    assert_eq!(FormationName::from_code(5), None);
}

#[test]
fn the_anchor_gate_is_wide_enough_to_be_invisible_to_a_real_formation() {
    // A full fleet at the default spacing. The gate is measured from THIS
    // drone, so the case it has to clear is the two stations furthest apart:
    // a drone on one of them must still see the other, or the law would
    // refuse to form up the shape it just generated.
    for name in FormationName::ALL {
        let f = Formation::built_in(name, &slots(24), SPACING);
        let gate = f.anchor_range_m();
        let ps = stations(&f);
        let worst = ps
            .iter()
            .flat_map(|a| ps.iter().map(move |b| (*a - *b).norm()))
            .fold(0.0f64, f64::max);
        assert!(
            worst < gate,
            "{name:?} spans {worst} m against a {gate} m gate"
        );
    }
}

#[test]
fn command_drives_the_station_error_to_zero() {
    let f = Formation::built_in(FormationName::Line, &[1, 2], SPACING);
    // Slot 1's station is 5 m west of the centroid; slot 2 is 5 m east.
    // Neighbour 2 sits 10 m east of us, so the centroid is 5 m east and our
    // station is exactly where we already are: zero command.
    let ns = [NeighborState::new(
        2,
        Ned::new(0.0, 10.0, 0.0),
        Ned::ZERO,
        0,
    )];
    let c = command(&f, 1, &ns, None, FORMATION_GAIN, 10.0).expect("station and anchor resolve");
    assert!(c.norm() < 1e-6, "already on station: {c:?}");

    // Displace: neighbour 30 m east means the centroid is 15 m east and our
    // station is 10 m east of us.
    let ns = [NeighborState::new(
        2,
        Ned::new(0.0, 30.0, 0.0),
        Ned::ZERO,
        0,
    )];
    let c = command(&f, 1, &ns, None, FORMATION_GAIN, 100.0).expect("resolves");
    assert!((c.e - 10.0).abs() < 1e-6, "{c:?}");
    // And it saturates at cruise rather than commanding 10 m/s at an SBC.
    let capped = command(&f, 1, &ns, None, FORMATION_GAIN, 2.0).expect("resolves");
    assert!((capped.norm() - 2.0).abs() < 1e-12);
}

#[test]
fn an_unregistered_drone_gets_no_formation_command() {
    let f = Formation::built_in(FormationName::Wedge, &[1, 2, 3], SPACING);
    assert_eq!(command(&f, 9, &[], None, FORMATION_GAIN, 10.0), None);
}
