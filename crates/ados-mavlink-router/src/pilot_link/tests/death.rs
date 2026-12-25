//! The failsafe for a pilot that dies while it flies.

use super::*;

const GUIDED: u32 = 4;
const LOITER: u32 = 5;
const LAND: u32 = 9;
const SMART_RTL: u32 = 21;

/// A fresh ArduPilot heartbeat of an armed vehicle in `mode`.
fn seen(mode: u32) -> HeartbeatView {
    HeartbeatView {
        autopilot: 3,
        armed: true,
        custom_mode: mode,
        age_ms: 0,
    }
}

fn rth() -> LossAction {
    LossAction::Rth
}

/// A link whose pilot flew `class` in `mode` and just went silent, and the
/// time its death is due.
fn dead(class: &str, mode: u32) -> (PilotLink, u64) {
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    link.on_state(&pilot_state("pilot", true, false, class));
    let t = link.alive_ms.load(Ordering::Relaxed);
    assert_eq!(link.death_mode_at(t, seen(mode), rth), None);
    (link, t + DEATH_MS)
}

/// What the check task sends from `from` for `ms`, checking every 100 ms with
/// each command written to the FC.
fn sends(link: &PilotLink, from: u64, ms: u64, fc: HeartbeatView) -> Vec<(u64, u32)> {
    (0..ms)
        .step_by(100)
        .filter_map(|dt| {
            let mode = link.death_mode_at(from + dt, fc, rth)?;
            link.death_mode_sent();
            Some((dt, mode))
        })
        .collect()
}

#[test]
fn the_configured_action_and_class_pick_the_mode() {
    for (class, guided, action, mode) in [
        ("multirotor", GUIDED, LossAction::Rth, SMART_RTL),
        ("multirotor", GUIDED, LossAction::Hold, LOITER),
        ("multirotor", GUIDED, LossAction::Land, LAND),
        ("fixedwing", 15, LossAction::Rth, 11),
        ("fixedwing", 15, LossAction::Hold, 12),
        ("vtol", 15, LossAction::Land, 20),
    ] {
        let (link, due) = dead(class, guided);
        assert_eq!(link.death_mode_at(due - 1, seen(guided), || action), None);
        assert_eq!(
            link.death_mode_at(due, seen(guided), || action),
            Some(mode),
            "{class} {action:?}"
        );
    }
}

/// The first frame is lost: the mode goes out again every 500 ms, and stops
/// once the heartbeat shows it.
#[test]
fn a_lost_command_is_resent_until_the_heartbeat_shows_the_mode() {
    let (link, due) = dead("fixedwing", 15);
    assert_eq!(
        sends(&link, due, 1_600, seen(15)),
        [(0, 11), (500, 11), (1_000, 11), (1_500, 11)]
    );
    assert_eq!(sends(&link, due + 1_600, 5_000, seen(11)), []);
    // It was entered: a mode picked afterwards is left alone.
    assert_eq!(sends(&link, due + 6_600, 5_000, seen(12)), []);
}

/// SmartRTL needs a recorded path. A copter that has not entered it within a
/// second lands instead, and that is resent too.
#[test]
fn a_copter_that_does_not_enter_smart_rtl_lands() {
    let (link, due) = dead("multirotor", GUIDED);
    assert_eq!(
        sends(&link, due, 2_100, seen(GUIDED)),
        [
            (0, SMART_RTL),
            (500, SMART_RTL),
            (1_000, LAND),
            (1_500, LAND),
            (2_000, LAND)
        ]
    );
    assert_eq!(sends(&link, due + 2_100, 3_000, seen(LAND)), []);

    let (link, due) = dead("multirotor", GUIDED);
    assert_eq!(sends(&link, due, 400, seen(GUIDED)), [(0, SMART_RTL)]);
    assert_eq!(sends(&link, due + 400, 3_000, seen(SMART_RTL)), []);
}

/// The landing answers a SmartRTL the FC had and did not fly, never one it
/// was not reached with or has not reported on yet.
#[test]
fn no_landing_before_the_fc_had_the_return() {
    // No writer: nothing reaches the FC.
    let (link, due) = dead("multirotor", GUIDED);
    for dt in [0, 500, 1_000, 1_500, 2_000] {
        assert_eq!(
            link.death_mode_at(due + dt, seen(GUIDED), rth),
            Some(SMART_RTL)
        );
    }
    // The link is back: the second counts from the first delivery.
    assert_eq!(
        sends(&link, due + 2_500, 1_100, seen(GUIDED)),
        [(0, SMART_RTL), (500, SMART_RTL), (1_000, LAND)]
    );

    // The only heartbeat is from before the command.
    let (link, due) = dead("multirotor", GUIDED);
    for dt in [0, 500, 1_000, 1_500] {
        let old = HeartbeatView {
            age_ms: dt + 100,
            ..seen(GUIDED)
        };
        assert_eq!(link.death_mode_at(due + dt, old, rth), Some(SMART_RTL));
        link.death_mode_sent();
    }
}

#[test]
fn the_pilot_returning_ends_the_failsafe() {
    let (link, due) = dead("fixedwing", 15);
    assert_eq!(sends(&link, due, 100, seen(15)), [(0, 11)]);
    // Restarted, the pilot leaves the vehicle to the FC.
    link.on_state(&pilot_state("fc_mode", true, false, "fixedwing"));
    assert_eq!(sends(&link, due, 9_000, seen(15)), []);
    // Flying again, a second death is a new failsafe.
    link.on_state(&pilot_state("skill", true, false, "fixedwing"));
    let t = link.alive_ms.load(Ordering::Relaxed);
    assert_eq!(sends(&link, t, 1_100, seen(15)), [(1_000, 11)]);
}

#[test]
fn disarming_ends_the_failsafe() {
    let (link, due) = dead("fixedwing", 15);
    assert_eq!(sends(&link, due, 100, seen(15)), [(0, 11)]);
    let disarmed = HeartbeatView {
        armed: false,
        ..seen(15)
    };
    assert_eq!(sends(&link, due + 100, 2_000, disarmed), []);
    assert_eq!(sends(&link, due + 2_100, 2_000, seen(15)), []);
}

/// The operator's mode command is never overridden, whether it comes after
/// the failsafe began or in the silence before it.
#[test]
fn a_client_mode_command_ends_the_failsafe() {
    let loiter = frame(&command_long(MavCmd::MAV_CMD_DO_SET_MODE, 1.0, 12.0));
    let (link, due) = dead("fixedwing", 15);
    assert_eq!(sends(&link, due, 100, seen(15)), [(0, 11)]);
    link.note_client_modes(&frame(&heartbeat()));
    assert_eq!(sends(&link, due + 500, 100, seen(15)), [(0, 11)]);
    link.note_client_modes(&loiter);
    assert_eq!(sends(&link, due + 1_000, 5_000, seen(15)), []);

    let (link, due) = dead("fixedwing", 15);
    link.note_client_modes(&loiter);
    assert_eq!(sends(&link, due, 5_000, seen(15)), []);
}

/// An RC switch or an FC failsafe changed the mode: it is not fought. A change
/// to GUIDED is the dead pilot's own last request.
#[test]
fn a_mode_someone_else_set_is_left_alone() {
    let (link, due) = dead("multirotor", GUIDED);
    assert_eq!(sends(&link, due, 100, seen(GUIDED)), [(0, SMART_RTL)]);
    assert_eq!(sends(&link, due + 100, 5_000, seen(LOITER)), []);

    let (link, due) = dead("multirotor", GUIDED);
    assert_eq!(sends(&link, due, 5_000, seen(LOITER)), []);

    let (link, due) = dead("multirotor", LOITER);
    assert_eq!(sends(&link, due, 100, seen(GUIDED)), [(0, SMART_RTL)]);
}

/// The mode numbers are ArduPilot's: PX4 reads them as other modes.
#[test]
fn no_mode_is_sent_to_a_firmware_other_than_ardupilot() {
    for autopilot in [0, 8, 12] {
        let (link, due) = dead("multirotor", GUIDED);
        let other = HeartbeatView {
            autopilot,
            ..seen(GUIDED)
        };
        assert_eq!(sends(&link, due, 5_000, other), [], "{autopilot}");
    }
}

#[test]
fn pilot_death_needs_the_pilot_flying() {
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::new(ControlMode::Ados, tx);
    assert_eq!(
        link.death_mode_at(10_000, seen(GUIDED), rth),
        None,
        "never heard"
    );
    let mut manual = pilot_state("pilot", true, false, "multirotor");
    if let rmpv::Value::Map(m) = &mut manual {
        m[0].1 = rmpv::Value::from("fc_manual");
    }
    for s in [
        pilot_state("fc_mode", true, false, "multirotor"),
        pilot_state("mission_fc", true, false, "multirotor"),
        pilot_state("pilot", false, true, "multirotor"),
        pilot_state("pilot", true, true, "multirotor"),
        manual,
    ] {
        link.on_state(&s);
        let t = link.alive_ms.load(Ordering::Relaxed);
        assert_eq!(
            link.death_mode_at(t + 5 * DEATH_MS, seen(GUIDED), rth),
            None,
            "{s}"
        );
    }
}

/// A pilot that lost the FC publishes `armed`/`landed` as nil: the vehicle
/// may still be flying, so its death still sets the loss mode, and a goto is
/// refused meanwhile.
#[test]
fn unknown_arm_state_keeps_the_pilot_flying() {
    let (link, _) = dead("multirotor", GUIDED);
    assert!(link.goto_ok.load(Ordering::Relaxed));
    let rmpv::Value::Map(mut unlinked) = pilot_state("pilot", true, false, "multirotor") else {
        unreachable!()
    };
    for (k, v) in &mut unlinked {
        if matches!(k.as_str(), Some("armed" | "landed")) {
            *v = rmpv::Value::Nil;
        }
    }
    link.on_state(&rmpv::Value::Map(unlinked));
    assert!(!link.goto_ok.load(Ordering::Relaxed));
    let t = link.alive_ms.load(Ordering::Relaxed);
    assert_eq!(
        link.death_mode_at(t + DEATH_MS, seen(GUIDED), rth),
        Some(SMART_RTL),
        "still treated as flying"
    );
}

/// In lockstep with a simulator, one step can take longer than [`DEATH_MS`] of
/// wall time: the pilot's silence is judged on the simulator's time, where it
/// lasted 100 ms, and its death is still found when sim time passes without
/// its state.
#[tokio::test(start_paused = true)]
async fn a_slow_simulator_step_is_not_a_dead_pilot() {
    let (clock, feed) = crate::clock::tests::sim_clock();
    let (tx, _rx) = mpsc::channel(4);
    let link = PilotLink::with_clock(ControlMode::Ados, tx, clock);
    let (tx, _rx) = mpsc::channel(4);
    let wall = PilotLink::new(ControlMode::Ados, tx);
    let fc = seen(GUIDED);
    crate::clock::tests::advance(&feed, 1, 59_840);
    let flying = pilot_state("skill", true, false, "multirotor");
    link.on_state(&flying);
    wall.on_state(&flying);
    tokio::time::advance(Duration::from_millis(1_130)).await;
    assert_eq!(
        wall.death_mode(fc, rth),
        Some(SMART_RTL),
        "on wall time the step reads as a dead pilot"
    );
    assert_eq!(link.death_mode(fc, rth), None);
    assert!(link.gating(), "still the pilot's motion");
    crate::clock::tests::advance(&feed, 2, 59_940);
    link.on_state(&flying);
    // The pilot gone while the simulator runs on: a second of sim time.
    crate::clock::tests::advance(&feed, 3, 60_939);
    assert_eq!(link.death_mode(fc, rth), None);
    crate::clock::tests::advance(&feed, 4, 60_940);
    assert_eq!(link.death_mode(fc, rth), Some(SMART_RTL));
}
