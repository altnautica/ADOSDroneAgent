//! Client position targets in each coordinate frame. The vehicle in [`AT`] is
//! at local (10, 20, -5), heading east, 5 m above a home 900 m above sea level.

use super::*;

const POSITION_AND_YAW: u16 = 2496;
const VELOCITY_ONLY: u16 = 1479;
/// 0.0001° of latitude, metres.
const NORTH_M: f32 = 11.12;

fn local(frame: MavFrame, p: [f32; 3], yaw: f32, mask: u16) -> MavMessage {
    MavMessage::SET_POSITION_TARGET_LOCAL_NED(SET_POSITION_TARGET_LOCAL_NED_DATA {
        x: p[0],
        y: p[1],
        z: p[2],
        yaw,
        type_mask: PositionTargetTypemask::from_bits_truncate(mask),
        target_system: 1,
        target_component: 1,
        coordinate_frame: frame,
        ..Default::default()
    })
}

fn global(frame: MavFrame, alt: f32) -> MavMessage {
    MavMessage::SET_POSITION_TARGET_GLOBAL_INT(SET_POSITION_TARGET_GLOBAL_INT_DATA {
        lat_int: 470_001_000,
        lon_int: 80_000_000,
        alt,
        yaw: 1.0,
        type_mask: PositionTargetTypemask::from_bits_truncate(POSITION_AND_YAW),
        target_system: 1,
        target_component: 1,
        coordinate_frame: frame,
        ..Default::default()
    })
}

fn reposition_int(frame: MavFrame, alt: f32) -> MavMessage {
    MavMessage::COMMAND_INT(COMMAND_INT_DATA {
        param1: -1.0,
        param2: 0.0,
        param3: 0.0,
        param4: f32::NAN,
        x: 470_001_000,
        y: 80_000_000,
        z: alt,
        command: MavCmd::MAV_CMD_DO_REPOSITION,
        target_system: 1,
        target_component: 1,
        frame,
        current: 0,
        autocontinue: 0,
    })
}

/// `msg`, whose id has the checksum seed `extra`, with the payload byte at `at`
/// set to `value` and the checksum redone: a frame id the dialect does not have
/// cannot be built through its types.
fn with_byte(msg: &MavMessage, extra: u8, at: usize, value: u8) -> Vec<u8> {
    let mut f = frame(msg);
    f[10 + at] = value;
    let end = f.len() - 2;
    let mut crc = 0xFFFFu16;
    for b in f[1..end].iter().copied().chain([extra]) {
        let mut t = b ^ (crc as u8);
        t ^= t << 4;
        let t = u16::from(t);
        crc = (crc >> 8) ^ (t << 8) ^ (t << 3) ^ (t >> 4);
    }
    f[end..].copy_from_slice(&crc.to_le_bytes());
    assert!(ados_protocol::mavlink::frame_checksum_ok(&f));
    f
}

#[track_caller]
fn assert_goto(msg: &MavMessage, want: [f32; 3], want_yaw: Option<f32>) {
    let out = filter(&frame(msg), &AT);
    assert!(out.kept.is_empty(), "the FC never sees it");
    let (p, yaw) = out.gotos[0];
    for i in 0..3 {
        assert!((p[i] - want[i]).abs() < 0.05, "{p:?}, want {want:?}");
    }
    match (yaw, want_yaw) {
        (Some(a), Some(b)) => assert!((a - b).abs() < 1e-3, "yaw {a}, want {b}"),
        (a, b) => assert_eq!(a, b),
    }
}

#[track_caller]
fn assert_dropped(bytes: &[u8], at: &VehicleRef) {
    let out = filter(bytes, at);
    assert!(out.kept.is_empty() && out.gotos.is_empty(), "{out:?}");
    assert_eq!(out.dropped, 1);
}

#[test]
fn local_ned_is_absolute_and_needs_no_position() {
    let m = local(
        MavFrame::MAV_FRAME_LOCAL_NED,
        [3.0, 4.0, -6.0],
        1.0,
        POSITION_AND_YAW,
    );
    assert_goto(&m, [3.0, 4.0, -6.0], Some(1.0));
    assert_eq!(
        classify(84, Some(&m), &VehicleRef::default()),
        Verdict::Goto([3.0, 4.0, -6.0], Some(1.0))
    );
}

#[test]
#[allow(deprecated)]
fn local_offset_ned_adds_the_current_position() {
    let m = local(
        MavFrame::MAV_FRAME_LOCAL_OFFSET_NED,
        [0.0, 0.0, -5.0],
        1.0,
        POSITION_AND_YAW,
    );
    assert_goto(&m, [10.0, 20.0, -10.0], Some(1.0));
    let lost = VehicleRef { local: None, ..AT };
    assert_dropped(&frame(&m), &lost);
}

#[test]
#[allow(deprecated)]
fn body_ned_is_an_offset_along_the_heading() {
    // Forward is east and right is south; the yaw is relative to the heading.
    let m = local(
        MavFrame::MAV_FRAME_BODY_NED,
        [3.0, 1.0, -2.0],
        1.0,
        POSITION_AND_YAW,
    );
    assert_goto(
        &m,
        [9.0, 23.0, -7.0],
        Some(1.0 + std::f32::consts::FRAC_PI_2),
    );
    assert_dropped(&frame(&m), &VehicleRef { yaw: None, ..AT });
}

#[test]
#[allow(deprecated)]
fn body_offset_ned_is_an_offset_along_the_heading() {
    // The sum passes south: the yaw stays in (-π, π].
    let m = local(
        MavFrame::MAV_FRAME_BODY_OFFSET_NED,
        [3.0, 1.0, -2.0],
        2.0,
        POSITION_AND_YAW,
    );
    let yaw = 2.0 + std::f32::consts::FRAC_PI_2 - std::f32::consts::TAU;
    assert_goto(&m, [9.0, 23.0, -7.0], Some(yaw));
}

#[test]
fn global_altitude_is_above_sea_level() {
    let want = [10.0 + NORTH_M, 20.0, -15.0];
    assert_goto(&global(MavFrame::MAV_FRAME_GLOBAL, 915.0), want, Some(1.0));
    assert_goto(
        &reposition_int(MavFrame::MAV_FRAME_GLOBAL, 915.0),
        want,
        None,
    );
}

#[test]
#[allow(deprecated)]
fn global_int_altitude_is_above_sea_level() {
    let want = [10.0 + NORTH_M, 20.0, -15.0];
    let f = MavFrame::MAV_FRAME_GLOBAL_INT;
    assert_goto(&global(f, 915.0), want, Some(1.0));
    assert_goto(&reposition_int(f, 915.0), want, None);
}

#[test]
fn global_relative_altitude_is_above_home() {
    let want = [10.0 + NORTH_M, 20.0, -15.0];
    let f = MavFrame::MAV_FRAME_GLOBAL_RELATIVE_ALT;
    assert_goto(&global(f, 15.0), want, Some(1.0));
    assert_goto(&reposition_int(f, 15.0), want, None);
    // COMMAND_LONG has no frame field: above home. Its latitude is an f32,
    // which puts 47.0001° 8 cm short.
    assert_goto(&reposition_long(), [21.04, 20.0, -10.0], None);
}

#[test]
#[allow(deprecated)]
fn global_relative_int_altitude_is_above_home() {
    let want = [10.0 + NORTH_M, 20.0, -15.0];
    let f = MavFrame::MAV_FRAME_GLOBAL_RELATIVE_ALT_INT;
    assert_goto(&global(f, 15.0), want, Some(1.0));
    assert_goto(&reposition_int(f, 15.0), want, None);
}

/// Frames with no conversion here are dropped, whether the dialect knows them
/// (terrain, FRD) or its decoder refuses them; they never reach the FC.
#[test]
fn a_target_in_an_unknown_frame_is_dropped() {
    let terrain = global(MavFrame::MAV_FRAME_GLOBAL_TERRAIN_ALT, 15.0);
    assert_dropped(&frame(&terrain), &AT);
    let frd = local(
        MavFrame::MAV_FRAME_BODY_FRD,
        [1.0, 0.0, 0.0],
        0.0,
        POSITION_AND_YAW,
    );
    assert_dropped(&frame(&frd), &AT);
    // `coordinate_frame` is the last payload byte of both targets.
    let near = local(
        MavFrame::MAV_FRAME_LOCAL_NED,
        [1.0, 0.0, 0.0],
        0.0,
        POSITION_AND_YAW,
    );
    assert_dropped(&with_byte(&near, 143, 52, 99), &AT);
    let far = global(MavFrame::MAV_FRAME_GLOBAL_RELATIVE_ALT, 15.0);
    assert_dropped(&with_byte(&far, 5, 52, 99), &AT);
}

/// A reposition that cannot be placed is dropped and its sender told so.
#[test]
fn a_reposition_in_an_unknown_frame_is_answered_failed() {
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    link.on_state(&pilot_state("pilot", true, false, "multirotor"));
    let known = reposition_int(MavFrame::MAV_FRAME_GLOBAL_RELATIVE_ALT, 15.0);
    for bytes in [
        frame(&reposition_int(
            MavFrame::MAV_FRAME_GLOBAL_TERRAIN_ALT,
            15.0,
        )),
        frame(&reposition_int(MavFrame::MAV_FRAME_LOCAL_NED, 15.0)),
        with_byte(&known, 158, 32, 99),
    ] {
        assert_dropped(&bytes, &AT);
        let out = filter(&bytes, &AT);
        assert_eq!(
            out.repositions,
            vec![Reposition {
                sys: 255,
                comp: 190,
                redirected: false
            }]
        );
        assert_eq!(
            ack_of(&link, out.repositions[0]).1,
            MavResult::MAV_RESULT_FAILED
        );
    }
}

#[test]
fn a_velocity_only_target_is_dropped() {
    let m = local(MavFrame::MAV_FRAME_LOCAL_NED, [0.0; 3], 0.0, VELOCITY_ONLY);
    assert_dropped(&frame(&m), &AT);
}

/// Targets are placed from what the FC reports now: a part of the state that
/// never arrived or went stale is not used.
#[tokio::test]
async fn a_stale_position_places_nothing() {
    let (clock, feed) = crate::clock::tests::sim_clock();
    crate::clock::tests::advance(&feed, 1, 1_000);
    let mut st = crate::state::VehicleState {
        clock,
        ..Default::default()
    };
    assert_eq!(VehicleRef::of(&st), VehicleRef::default());
    for m in [
        MavMessage::LOCAL_POSITION_NED(LOCAL_POSITION_NED_DATA {
            x: 1.0,
            ..Default::default()
        }),
        MavMessage::ATTITUDE(ATTITUDE_DATA {
            yaw: 0.5,
            ..Default::default()
        }),
        MavMessage::GLOBAL_POSITION_INT(GLOBAL_POSITION_INT_DATA {
            lat: 470_000_000,
            lon: 80_000_000,
            alt: 905_000,
            relative_alt: 5_000,
            ..Default::default()
        }),
    ] {
        st.update_from_message(&m, "t");
    }
    let at = VehicleRef::of(&st);
    assert_eq!((at.local, at.yaw), (Some([1.0, 0.0, 0.0]), Some(0.5)));
    assert_eq!(at.global, AT.global);
    crate::clock::tests::advance(&feed, 2, 2_000);
    assert_eq!(VehicleRef::of(&st), VehicleRef::default());
}
