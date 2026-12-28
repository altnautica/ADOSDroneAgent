use super::*;
use ados_swarm::status::STATUS_PRECEDENCE_MASK;
use ados_swarm::ModePrecedence;
use serde_json::json;

/// A beacon from a snapshot whose position fix is fresh.
fn fixed(state: Option<&Value>, slot: u8, seq_ms: u16) -> SwarmBeacon {
    beacon_from_state(state, true, slot, seq_ms)
}

fn flying() -> Value {
    json!({
        "armed": true,
        "mode": "GUIDED",
        "position": {"lat": 12.9716, "lon": -77.5946, "alt_msl": 920.0, "alt_rel": 32.5},
        "velocity": {"vx": 1.2, "vy": -0.4, "vz": -0.07},
        "gps": {"fix_type": 3, "satellites": 14},
    })
}

#[test]
fn a_flying_snapshot_maps_every_field_into_the_beacon() {
    let b = fixed(Some(&flying()), 3, 41234);
    assert_eq!(b.slot, 3);
    assert_eq!(b.seq_ms, 41234);
    assert_eq!(b.lat, 129_716_000);
    assert_eq!(b.lon, -775_946_000);
    assert_eq!(b.alt_msl_dm, 9_200, "alt_msl in decimetres");
    assert_eq!(b.vx_cms, 120);
    assert_eq!(b.vy_cms, -40);
    assert_eq!(b.vz_cms, -7);
    assert!(b.armed() && b.guided() && b.gps_ok());
    assert!(!b.full_video() && !b.emergency());
    // The precedence field has no source here and stays zero, so every reader
    // decodes `hold` until the autonomy layer sets it.
    assert_eq!(b.status & STATUS_PRECEDENCE_MASK, 0);
    assert_eq!(b.precedence(), ModePrecedence::Hold);
}

/// The autonomy layer publishes its ACTIVE level into the snapshot and the beacon
/// must carry it, because that is the only way a peer or the operator learns which
/// level actually governs this aircraft rather than which was commanded. Mode
/// ambiguity of exactly this kind is implicated in a long series of
/// supervisory-control losses.
#[test]
fn the_precedence_field_tracks_the_swarm_precedence_extra() {
    for level in ModePrecedence::ARBITRATION_ORDER {
        let mut s = flying();
        s["swarm_precedence"] = json!(level.as_wire());
        let b = fixed(Some(&s), 3, 0);
        assert_eq!(b.precedence(), level, "{level:?} did not reach the beacon");
        // It survives the wire, so a peer decodes the same level.
        assert_eq!(
            SwarmBeacon::decode(&b.encode()).unwrap().precedence(),
            level
        );
        // And the condition bits are untouched by the precedence write.
        assert!(b.armed() && b.guided() && b.gps_ok());
    }
}

/// An unknown or malformed level must read as `hold`, never as an authority the
/// reader would act on, and never as a panic: a newer router in a mixed-version
/// fleet is a realistic mid-upgrade state.
#[test]
fn an_unknown_precedence_string_degrades_to_hold() {
    for bad in [
        json!("orbit"),
        json!(""),
        json!(null),
        json!(4),
        json!(true),
    ] {
        let mut s = flying();
        s["swarm_precedence"] = bad.clone();
        let b = fixed(Some(&s), 3, 0);
        assert_eq!(b.precedence(), ModePrecedence::Hold, "{bad}");
        assert_eq!(b.status & STATUS_PRECEDENCE_MASK, 0, "{bad} left bits set");
    }
    // And the round trip through the string table is exact for every real level.
    for level in ModePrecedence::ARBITRATION_ORDER {
        assert_eq!(ModePrecedence::from_wire(level.as_wire()), level);
    }
}

/// The emergency bit says the separation layer has taken over. It must be the
/// router's flag verbatim, and it must not be inferrable from anything else —
/// a drone whose separation layer is holding it away from a neighbour is a
/// different situation from one merely flying a formation.
#[test]
fn the_emergency_bit_tracks_the_swarm_emergency_extra() {
    let mut engaged = flying();
    engaged["swarm_emergency"] = json!(true);
    engaged["swarm_precedence"] = json!("hard-separation");
    let b = fixed(Some(&engaged), 3, 0);
    assert!(b.emergency());
    assert_eq!(b.precedence(), ModePrecedence::HardSeparation);
    // Still armed/guided/fixed: the override is an addition, not a replacement.
    assert!(b.armed() && b.guided() && b.gps_ok());

    // Absent, false, or a non-bool all read as not-in-override.
    for quiet in [
        None,
        Some(json!(false)),
        Some(json!(null)),
        Some(json!("yes")),
    ] {
        let mut s = flying();
        if let Some(v) = quiet.clone() {
            s["swarm_emergency"] = v;
        }
        let quiet_beacon = fixed(Some(&s), 3, 0);
        assert!(
            quiet_beacon.status & STATUS_EMERGENCY == 0,
            "{quiet:?} must not raise the emergency bit"
        );
    }
}

/// `alt_msl`, not `alt_rel`: a height above home means something else on every
/// aircraft of the fleet, and two pads at different heights would put two
/// aircraft at one true height apart on paper.
#[test]
fn altitude_is_mean_sea_level_never_home_relative() {
    let mut higher_pad = flying();
    higher_pad["position"]["alt_rel"] = json!(27.5);
    for state in [flying(), higher_pad] {
        let b = fixed(Some(&state), 1, 0);
        assert!((b.alt_msl_m() - 920.0).abs() < 1e-9);
    }
}

/// Off the ground by the autopilot's word, by height when it gives none, and
/// still so with a dead fix.
#[test]
fn the_airborne_flag_follows_the_landed_state_then_the_height() {
    let airborne = |armed: bool, landed: Value, alt_rel: f64, trusted: bool| {
        let mut s = flying();
        s["armed"] = json!(armed);
        s["landed_state"] = landed;
        s["position"]["alt_rel"] = json!(alt_rel);
        beacon_from_state(Some(&s), trusted, 1, 0).airborne
    };
    assert!(airborne(true, json!("in_air"), 0.0, true));
    assert!(airborne(true, json!("landing"), 0.4, true));
    assert!(!airborne(true, json!("on_ground"), 12.0, true));
    for unknown in [json!(null), json!("undefined"), json!(3)] {
        assert!(airborne(true, unknown.clone(), 12.0, true));
        assert!(!airborne(true, unknown.clone(), 0.2, true));
    }
    assert!(!airborne(false, json!("in_air"), 12.0, true), "disarmed");
    assert!(airborne(true, json!("in_air"), 12.0, false), "a dead fix");
}

#[test]
fn the_swarm_extra_says_what_the_node_takes_part_in() {
    let mut s = flying();
    s["swarm"] = json!({
        "behaviour": "flocking",
        "table_hash": 0xDEAD_BEEFu32,
        "return_alt_m": 35.04,
        "return_layer_m": 40.0,
    });
    let b = fixed(Some(&s), 3, 0);
    assert_eq!(b.behaviour, SwarmMode::Flocking);
    assert_eq!(b.table_hash, 0xDEAD_BEEF);
    assert_eq!(b.return_alt_dm, Some(350));
    let own = own_status(&b, Some(&s));
    assert_eq!(
        (own.alt_msl_m, own.return_layer_m),
        (Some(920.0), Some(40.0))
    );

    for nothing in [
        json!(null),
        json!({}),
        json!({"behaviour": "orbit", "table_hash": -1, "return_alt_m": null}),
        json!({"return_alt_m": 0.0}),
    ] {
        s["swarm"] = nothing.clone();
        let b = fixed(Some(&s), 3, 0);
        assert_eq!(b.behaviour, SwarmMode::Hold, "{nothing}");
        assert_eq!((b.table_hash, b.return_alt_dm), (0, None), "{nothing}");
        assert_eq!(own_status(&b, Some(&s)).return_layer_m, None);
    }
}

/// An empty or absent snapshot must produce a beacon that reads as "on the bus,
/// no fix, not armed" rather than one that looks like a vehicle at 0°N 0°E with
/// a good fix.
#[test]
fn an_absent_or_empty_snapshot_yields_a_flagless_beacon() {
    for state in [None, Some(&json!({})), Some(&json!("not an object"))] {
        let b = fixed(state, 9, 7);
        assert_eq!(b.slot, 9);
        assert_eq!(b.seq_ms, 7);
        assert_eq!(b.status, 0, "no condition bit may be set without a source");
        assert!(!b.gps_ok(), "no fix is claimed");
        assert_eq!((b.lat, b.lon, b.alt_msl_dm), (0, 0, 0));
        assert_eq!((b.vx_cms, b.vy_cms, b.vz_cms), (0, 0, 0));
    }
}

/// A partial snapshot must not poison the fields it does carry. This is the
/// steady state on a drone whose GPS has not locked yet.
#[test]
fn a_partial_snapshot_carries_what_it_has_and_zeroes_the_rest() {
    let b = fixed(
        Some(&json!({"armed": true, "position": {"lat": 1.0}})),
        2,
        0,
    );
    assert!(b.armed());
    assert_eq!(b.lat, 10_000_000);
    assert_eq!(b.lon, 0, "an absent longitude is zero, not garbage");
    assert!(!b.gps_ok());
    assert!(!b.guided());
}

/// The GPS gate is a threshold, not an equality: fix types above 3D (RTK) are
/// better fixes and must not read as unusable.
#[test]
fn the_gps_bit_is_a_threshold_at_a_three_dimensional_fix() {
    let with_fix = |t: i64| fixed(Some(&json!({"gps": {"fix_type": t}})), 1, 0).gps_ok();
    assert!(!with_fix(0), "no fix");
    assert!(!with_fix(1), "no fix");
    assert!(!with_fix(2), "2D has no altitude");
    assert!(with_fix(3), "3D");
    assert!(with_fix(4), "DGPS");
    assert!(with_fix(5), "RTK float");
    assert!(with_fix(6), "RTK fixed");
    assert_eq!(MIN_USABLE_FIX_TYPE, 3);
}

/// The guided bit gates whether the autonomy layer may command this vehicle, so
/// the mode match must not be fooled by case or by a different mode.
#[test]
fn the_guided_bit_matches_the_mode_string_case_insensitively() {
    let in_mode = |m: &str| fixed(Some(&json!({"mode": m})), 1, 0).guided();
    assert!(in_mode("GUIDED"));
    assert!(in_mode("guided"));
    assert!(in_mode("Guided"));
    // PX4 has no mode called GUIDED. Its equivalent is OFFBOARD, so a PX4
    // vehicle that was correctly placed in the one mode that accepts our
    // setpoints used to advertise itself to the whole fleet as
    // un-commandable, and nothing an operator could do would change that.
    assert!(in_mode("OFFBOARD"));
    assert!(in_mode("offboard"));
    assert!(in_mode("GUIDED_NOGPS"));
    assert!(!in_mode("STABILIZE"));
    assert!(!in_mode("AUTO"));
    // PX4 ignores offboard setpoints under AUTO, so admitting these would
    // advertise a vehicle as commandable while its commands went nowhere.
    assert!(!in_mode("AUTO.LOITER"));
    assert!(!in_mode("AUTO.MISSION"));
    assert!(!in_mode("LOITER"));
    assert!(!in_mode(""));
    // A non-string mode does not panic and does not claim guided.
    assert!(!fixed(Some(&json!({"mode": 4})), 1, 0).guided());
}

/// The full-video bit says the video tier is `main`, and an absent or null tier must
/// not set it: that would have 24 drones each claiming the full video
/// allocation.
#[test]
fn the_full_video_bit_is_set_only_at_the_main_tier() {
    let full = |tier: Value| {
        let mut s = flying();
        s["video_tier"] = tier;
        fixed(Some(&s), 1, 0).full_video()
    };
    assert!(full(json!("main")));
    for below in ["grid", "low", "thumb"] {
        assert!(!full(json!(below)), "{below}");
    }
    assert!(!full(json!("MAIN")), "the wire value is exactly `main`");
    assert!(!full(json!(null)));
    assert!(!full(json!(true)));
    assert!(!fixed(Some(&flying()), 1, 0).full_video(), "absent key");
}

/// An out-of-range reading must clamp, never wrap: a wrapped velocity turns a
/// northbound neighbour into a southbound one, which is exactly the input that
/// would make the separation layer steer into it.
#[test]
fn out_of_range_readings_saturate_rather_than_wrapping() {
    let b = fixed(
        Some(&json!({
            "position": {"lat": 1e9, "lon": -1e9, "alt_msl": 1e9},
            "velocity": {"vx": 1e9, "vy": -1e9, "vz": -1e9},
        })),
        1,
        0,
    );
    assert_eq!(b.lat, i32::MAX);
    assert_eq!(b.lon, i32::MIN);
    assert_eq!(b.alt_msl_dm, i32::MAX);
    assert_eq!(b.vx_cms, i16::MAX);
    assert_eq!(b.vy_cms, i16::MIN);
    assert_eq!(b.vz_cms, i16::MIN);
}

/// JSON has no infinity and no NaN, so a non-finite flight-controller reading
/// cannot reach this function as a number at all — `serde_json` renders it as
/// `null`, which reads as "no reading" and yields 0.
///
/// Worth pinning rather than assuming: 0 m/s is the honest answer for a velocity
/// the vehicle could not report, and it is emphatically NOT the saturated
/// extreme a reader might expect from the clamping above. A `null` position
/// likewise reads as 0, and the accompanying GPS bit stays clear, so no consumer
/// mistakes it for a fix at the equator.
#[test]
fn a_non_finite_reading_arrives_as_null_and_reads_as_no_reading() {
    let wire = json!({
        "position": {"lat": f64::NAN, "lon": f64::INFINITY},
        "velocity": {"vx": f64::INFINITY, "vy": f64::NEG_INFINITY, "vz": f64::NAN},
    });
    // The premise: serde_json cannot represent these, so they are already null.
    assert_eq!(wire["velocity"]["vx"], json!(null));
    assert_eq!(wire["position"]["lat"], json!(null));

    let b = fixed(Some(&wire), 1, 0);
    assert_eq!((b.vx_cms, b.vy_cms, b.vz_cms), (0, 0, 0));
    assert_eq!((b.lat, b.lon), (0, 0));
    assert!(!b.gps_ok(), "a zeroed position must not read as a fix");
}

/// The whole point of the pure conversion: a filled beacon survives the wire
/// unchanged, so what a neighbour decodes is what the flight controller said.
#[test]
fn a_filled_beacon_round_trips_through_the_wire() {
    let b = fixed(Some(&flying()), 3, 41234);
    assert_eq!(SwarmBeacon::decode(&b.encode()), Some(b));
}

/// A dead fix under a live producer zeroes what receivers dead-reckon and
/// clears GPS_OK, but keeps every bit that says what the aircraft is doing.
/// Zeroing those too broadcast an armed, guided drone in hard separation as a
/// disarmed `hold` drone.
#[test]
fn an_untrusted_fix_keeps_the_condition_bits_and_precedence() {
    let mut s = flying();
    s["video_tier"] = json!("main");
    s["swarm_emergency"] = json!(true);
    s["swarm_precedence"] = json!("hard-separation");
    let b = beacon_from_state(Some(&s), false, 3, 77);
    assert_eq!((b.lat, b.lon, b.alt_msl_dm), (0, 0, 0));
    assert_eq!((b.vx_cms, b.vy_cms, b.vz_cms), (0, 0, 0));
    assert!(!b.gps_ok(), "a dead fix must not claim GPS_OK");
    assert!(b.armed() && b.guided() && b.full_video() && b.emergency());
    assert_eq!(b.precedence(), ModePrecedence::HardSeparation);
    assert_eq!((b.slot, b.seq_ms), (3, 77));
}
