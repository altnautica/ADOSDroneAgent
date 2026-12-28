use super::*;
use ados_swarm::status::STATUS_PRECEDENCE_SHIFT;

/// A beacon with every field distinct, so a swapped or overlapping offset in
/// `encode`/`decode` cannot round-trip. Deliberately uses negative values in
/// every signed field: a sign-extension bug (reading an `i16` as `u16`) is
/// the most plausible codec fault and only a negative value catches it.
fn sample() -> SwarmBeacon {
    SwarmBeacon {
        slot: 7,
        seq_ms: 0xBEEF,
        lat: 129_716_000,
        lon: -775_946_000,
        alt_msl_dm: -325,
        vx_cms: 120,
        vy_cms: -40,
        vz_cms: -7,
        status: STATUS_ARMED | STATUS_GUIDED | STATUS_GPS_OK,
        airborne: true,
        stop_latched: false,
        behaviour: SwarmMode::Formation,
        table_hash: 0x89AB_CDEF,
        epoch: 0x0123_4567,
        return_alt_dm: Some(450),
    }
}

#[test]
fn encode_decode_round_trips_byte_exactly() {
    let b = sample();
    assert_eq!(b.encode().len(), BEACON_WIRE_LEN);
    assert_eq!(SwarmBeacon::decode(&b.encode()), Some(b));
    // Every flag on its own, and a height nobody knows.
    for behaviour in [SwarmMode::Hold, SwarmMode::Flocking, SwarmMode::Formation] {
        for (airborne, stop_latched) in [(false, true), (true, false), (true, true)] {
            let b = SwarmBeacon {
                airborne,
                stop_latched,
                behaviour,
                return_alt_dm: None,
                ..sample()
            };
            assert_eq!(SwarmBeacon::decode(&b.encode()), Some(b));
        }
    }
}

/// Pins the byte layout itself, not just the round-trip. A round-trip test
/// passes even if encode and decode agree on a WRONG layout; this fails the
/// moment a field moves, changes width, or flips endianness, which would
/// silently desync two agent versions in one fleet.
#[test]
fn the_byte_layout_is_pinned_little_endian() {
    let wire = sample().encode();
    assert_eq!(wire[0], 7, "slot at offset 0");
    assert_eq!(&wire[1..3], &[0xEF, 0xBE], "seq_ms LE at 1..3");
    assert_eq!(&wire[3..7], &129_716_000i32.to_le_bytes(), "lat at 3..7");
    assert_eq!(&wire[7..11], &(-775_946_000i32).to_le_bytes(), "lon");
    assert_eq!(&wire[11..15], &(-325i32).to_le_bytes(), "altitude");
    assert_eq!(&wire[15..17], &120i16.to_le_bytes(), "north");
    assert_eq!(&wire[17..19], &(-40i16).to_le_bytes(), "east");
    assert_eq!(&wire[19..21], &(-7i16).to_le_bytes(), "down");
    assert_eq!(wire[21], STATUS_ARMED | STATUS_GUIDED | STATUS_GPS_OK);
    assert_eq!(wire[22], 0b1001, "airborne, formation");
    assert_eq!(&wire[23..27], &[0xEF, 0xCD, 0xAB, 0x89], "table hash");
    assert_eq!(&wire[27..31], &[0x67, 0x45, 0x23, 0x01], "epoch");
    assert_eq!(&wire[31..33], &450u16.to_le_bytes(), "return height");
}

/// The altitude field reaches any airfield on earth.
#[test]
fn an_altitude_above_3276_metres_survives_the_wire() {
    let high = SwarmBeacon {
        alt_msl_dm: 41_500,
        ..sample()
    };
    let back = SwarmBeacon::decode(&high.encode()).unwrap();
    assert!((back.alt_msl_m() - 4150.0).abs() < 1e-9);
}

#[test]
fn an_unknown_behaviour_is_a_message_this_build_does_not_read() {
    let mut wire = sample().encode();
    wire[22] |= BEHAVIOUR_MASK;
    assert_eq!(SwarmBeacon::decode(&wire), None);
}

#[test]
fn a_short_or_long_body_is_rejected_rather_than_partially_read() {
    let wire = sample().encode();
    assert_eq!(SwarmBeacon::decode(&wire[..BEACON_WIRE_LEN - 1]), None);
    let mut long = wire.to_vec();
    long.push(0);
    assert_eq!(SwarmBeacon::decode(&long), None);
    assert_eq!(SwarmBeacon::decode(&[]), None);
}

#[test]
fn scaled_accessors_undo_the_mavlink_encodings() {
    let b = sample();
    assert!((b.lat_deg() - 12.9716).abs() < 1e-9);
    assert!((b.lon_deg() - -77.5946).abs() < 1e-9);
    assert!((b.alt_msl_m() - -32.5).abs() < 1e-9);
    assert_eq!(b.return_alt_m(), Some(45.0));
    assert!((b.vx_ms() - 1.20).abs() < 1e-9);
    assert!((b.vy_ms() - -0.40).abs() < 1e-9);
    assert!((b.vz_ms() - -0.07).abs() < 1e-9);
}

/// Heading is derived, so a wrong argument order (`atan2(vx, vy)`) or a
/// missing wrap would silently mirror every drone's icon on the map. Each
/// case pins a cardinal or diagonal the two bugs disagree on.
#[test]
fn heading_is_atan2_east_north_wrapped_to_a_full_circle() {
    let with = |vx: i16, vy: i16| {
        SwarmBeacon {
            vx_cms: vx,
            vy_cms: vy,
            ..SwarmBeacon::default()
        }
        .heading_deg()
    };
    assert!((with(100, 0) - 0.0).abs() < 1e-6, "due north");
    assert!((with(0, 100) - 90.0).abs() < 1e-6, "due east");
    assert!((with(-100, 0) - 180.0).abs() < 1e-6, "due south");
    // The wrap: atan2 returns -90 here, which must present as 270.
    assert!((with(0, -100) - 270.0).abs() < 1e-6, "due west");
    assert!((with(100, 100) - 45.0).abs() < 1e-6, "north-east");
    assert!((with(100, -100) - 315.0).abs() < 1e-6, "north-west");
    // Every derived heading is inside the half-open circle.
    for (vx, vy) in [(0, 0), (1, -1), (-1, -1), (-1, 1), (32767, -32768)] {
        let h = with(vx, vy);
        assert!((0.0..360.0).contains(&h), "heading {h} out of [0,360)");
    }
}

#[test]
fn each_status_bit_reads_independently() {
    let flag = |bit: u8| SwarmBeacon {
        status: bit,
        ..SwarmBeacon::default()
    };
    assert!(flag(STATUS_ARMED).armed());
    assert!(flag(STATUS_GUIDED).guided());
    assert!(flag(STATUS_EMERGENCY).emergency());
    assert!(flag(STATUS_GPS_OK).gps_ok());
    assert!(flag(STATUS_FULL_VIDEO).full_video());
    // Every bit set in isolation leaves the other four clear — no blending.
    let armed = flag(STATUS_ARMED);
    assert!(!armed.guided() && !armed.emergency() && !armed.gps_ok() && !armed.full_video());
    let full = flag(STATUS_FULL_VIDEO);
    assert!(!full.armed() && !full.guided() && !full.emergency() && !full.gps_ok());
}

/// The five condition bits and the three precedence bits must not overlap: an
/// overlap would make setting a precedence level silently arm a drone.
#[test]
fn condition_bits_and_the_precedence_field_are_disjoint() {
    let conditions =
        STATUS_ARMED | STATUS_GUIDED | STATUS_EMERGENCY | STATUS_GPS_OK | STATUS_FULL_VIDEO;
    assert_eq!(conditions & STATUS_PRECEDENCE_MASK, 0);
    assert_eq!(conditions | STATUS_PRECEDENCE_MASK, 0xFF, "no wasted bit");
    assert_eq!(STATUS_PRECEDENCE_MASK >> STATUS_PRECEDENCE_SHIFT, 0b111);
}

/// A node with no autonomy layer running leaves bits 5-7 at zero and every
/// reader decodes `hold`.
#[test]
fn a_beacon_with_no_precedence_source_reads_hold_with_the_field_zeroed() {
    let b = SwarmBeacon {
        status: STATUS_ARMED | STATUS_GPS_OK,
        ..SwarmBeacon::default()
    };
    assert_eq!(b.status & STATUS_PRECEDENCE_MASK, 0);
    assert_eq!(b.precedence(), ModePrecedence::Hold);
    assert_eq!(b.precedence().as_wire(), "hold");
}

#[test]
fn set_precedence_replaces_the_field_and_preserves_the_conditions() {
    let mut b = SwarmBeacon {
        status: STATUS_ARMED | STATUS_FULL_VIDEO,
        ..SwarmBeacon::default()
    };
    b.set_precedence(ModePrecedence::Formation);
    assert_eq!(b.precedence(), ModePrecedence::Formation);
    assert!(
        b.armed() && b.full_video(),
        "conditions survive a precedence write"
    );
    // Overwriting is idempotent in the condition bits and total in the field.
    b.set_precedence(ModePrecedence::HardSeparation);
    assert_eq!(b.precedence(), ModePrecedence::HardSeparation);
    assert!(b.armed() && b.full_video());
    // And it survives the wire.
    let wire = b.encode();
    assert_eq!(
        SwarmBeacon::decode(&wire).unwrap().precedence(),
        ModePrecedence::HardSeparation
    );
}
