//! [`Failsafes`] decided from plain inputs: no pilot, FC or world.

use ados_protocol::pilot::Owner;

use super::super::energy::Reserve;
use super::{Battery, BatteryStep, FailsafeAction, Failsafes, Inputs};
use crate::config::LinkLossAction;

const WINDOW_MS: u64 = 5_000;

fn flying(owner: Owner) -> Inputs {
    Inputs {
        owner,
        session: true,
        airborne: true,
        rc_present: true,
        routed: false,
        landing: false,
        fc_returns_or_lands: false,
        link_window_ms: WINDOW_MS,
        link_loss_action: LinkLossAction::Rth,
    }
}

fn low(pct: f32) -> Battery {
    Battery {
        pct,
        low_pct: 20.0,
        airborne: true,
        land: false,
        reserve: None,
        held_off: false,
        countdown_s: 10,
    }
}

#[test]
fn controller_lost_fires_once_until_the_sticks_return() {
    let mut fs = Failsafes::default();
    let i = flying(Owner::Pilot);
    fs.on_input(0);
    assert!(!fs.controller_lost(200, &i), "fresh sticks");
    assert!(fs.controller_lost(400, &i));
    assert!(!fs.controller_lost(420, &i), "shown once");
    fs.on_input(500);
    assert!(!fs.controller_lost(600, &i));
    assert!(fs.controller_lost(900, &i), "re-armed by the next input");
}

#[test]
fn controller_lost_needs_the_pilot_flying_a_session() {
    let mut fs = Failsafes::default();
    fs.on_input(0);
    assert!(!fs.controller_lost(1_000, &flying(Owner::Skill)));
    let no_session = Inputs {
        session: false,
        ..flying(Owner::Pilot)
    };
    assert!(!fs.controller_lost(1_000, &no_session));
}

#[test]
fn link_loss_takes_the_configured_action_once_per_silence() {
    for (cfg, want) in [
        (LinkLossAction::Rth, FailsafeAction::Rth("link_loss")),
        (LinkLossAction::Land, FailsafeAction::Land),
        (LinkLossAction::Hold, FailsafeAction::Hold),
    ] {
        let mut fs = Failsafes::default();
        let i = Inputs {
            link_loss_action: cfg,
            ..flying(Owner::Skill)
        };
        fs.timers.on_surface(0);
        assert_eq!(fs.tick(WINDOW_MS - 1, &i), None);
        assert_eq!(fs.tick(WINDOW_MS, &i), Some(want));
        assert_eq!(fs.tick(WINDOW_MS + 20, &i), None, "once per silence");
        fs.timers.on_surface(WINDOW_MS + 100);
        assert_eq!(fs.tick(2 * WINDOW_MS + 100, &i), Some(want));
    }
}

#[test]
fn link_loss_leaves_ground_fc_owned_and_routed_flight_alone() {
    let cases = [
        Inputs {
            airborne: false,
            ..flying(Owner::Skill)
        },
        flying(Owner::FcMode),
        Inputs {
            routed: true,
            ..flying(Owner::Goto)
        },
    ];
    for i in cases {
        let mut fs = Failsafes::default();
        fs.timers.on_surface(0);
        assert_eq!(fs.tick(10 * WINDOW_MS, &i), None, "{i:?}");
    }
}

#[test]
fn without_rc_a_landing_or_fc_return_is_left_alone() {
    let no_rc = Inputs {
        rc_present: false,
        ..flying(Owner::Skill)
    };
    for i in [
        Inputs {
            landing: true,
            ..no_rc
        },
        Inputs {
            fc_returns_or_lands: true,
            ..no_rc
        },
    ] {
        let mut fs = Failsafes::default();
        fs.timers.on_surface(0);
        assert_eq!(fs.tick(10 * WINDOW_MS, &i), None);
    }
}

#[test]
fn low_battery_counts_down_then_returns_once() {
    let mut fs = Failsafes::default();
    assert_eq!(fs.battery(0, &low(25.0)), None, "above the floor");
    let Some(BatteryStep::Countdown { key, in_s, need }) = fs.battery(1_000, &low(19.0)) else {
        panic!("no countdown");
    };
    assert_eq!(key, "pilot.banner.low_battery_rth");
    assert_eq!(in_s, 10);
    assert_eq!((need.basis, need.action), ("floor", "rth"));
    assert_eq!(fs.low_batt_action, Some("rth"));
    assert_eq!(fs.rth_deadline_ms, Some(11_000));
    assert_eq!(fs.battery(10_999, &low(19.0)), None, "still counting");
    let Some(BatteryStep::Fire { action, .. }) = fs.battery(11_000, &low(19.0)) else {
        panic!("no fire");
    };
    assert_eq!(action, FailsafeAction::Rth("low_battery"));
    assert_eq!(fs.rth_deadline_ms, None);
    assert_eq!(fs.battery(20_000, &low(18.0)), None, "fired once");
}

#[test]
fn a_landing_multirotor_counts_down_to_land() {
    let mut fs = Failsafes::default();
    let b = Battery {
        land: true,
        ..low(19.0)
    };
    let Some(BatteryStep::Countdown { key, .. }) = fs.battery(0, &b) else {
        panic!("no countdown");
    };
    assert_eq!(key, "pilot.banner.low_battery_land_in");
    let Some(BatteryStep::Fire { action, need }) = fs.battery(10_000, &b) else {
        panic!("no fire");
    };
    assert_eq!(action, FailsafeAction::Land);
    assert_eq!(need.action, "land");
}

#[test]
fn an_energy_shortfall_starts_above_the_floor_and_withdraws_when_covered() {
    let mut fs = Failsafes::default();
    let short = Reserve {
        need_pct: 40.0,
        energy: true,
        short: true,
        return_s: 90.0,
    };
    let b = Battery {
        reserve: Some(short),
        ..low(38.0)
    };
    let Some(BatteryStep::Countdown { key, need, .. }) = fs.battery(0, &b) else {
        panic!("no countdown");
    };
    assert_eq!(key, "pilot.banner.low_battery_rth_energy");
    assert_eq!(
        (need.need_pct, need.basis, need.return_s),
        (40.0, "energy", 90.0)
    );
    // The way home shrank: the need falls well below the charge.
    let covered = Battery {
        reserve: Some(Reserve {
            need_pct: 30.0,
            short: false,
            ..short
        }),
        ..low(38.0)
    };
    assert_eq!(
        fs.battery(1_000, &covered),
        Some(BatteryStep::Withdrawn { need_pct: 30.0 })
    );
    assert_eq!((fs.rth_deadline_ms, fs.low_batt_action), (None, None));
}

#[test]
fn an_operator_cancel_holds_until_the_charge_recovers() {
    let mut fs = Failsafes::default();
    assert!(matches!(
        fs.battery(0, &low(19.0)),
        Some(BatteryStep::Countdown { .. })
    ));
    assert!(fs.cancel());
    fs.low_batt_cancelled = true;
    assert!(!fs.cancel(), "nothing left to cancel");
    assert_eq!(fs.battery(20_000, &low(18.0)), None, "cancelled");
    // 5 % above the need again re-arms it.
    assert_eq!(fs.battery(21_000, &low(26.0)), None);
    assert!(!fs.low_batt_cancelled);
    assert!(matches!(
        fs.battery(22_000, &low(19.0)),
        Some(BatteryStep::Countdown { .. })
    ));
}

#[test]
fn held_off_or_landed_starts_nothing_and_disarm_resets() {
    let mut fs = Failsafes::default();
    let held = Battery {
        held_off: true,
        ..low(10.0)
    };
    assert_eq!(fs.battery(0, &held), None);
    let ground = Battery {
        airborne: false,
        ..low(10.0)
    };
    assert_eq!(fs.battery(0, &ground), None);
    assert!(matches!(
        fs.battery(1_000, &low(10.0)),
        Some(BatteryStep::Countdown { .. })
    ));
    fs.on_disarmed();
    assert_eq!((fs.rth_deadline_ms, fs.low_batt_action), (None, None));
    assert!(!fs.low_batt_cancelled);
}
