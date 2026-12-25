//! An operator's stop while the setup wizard's take-off is on the ground: the
//! wizard spins it down, and the tuning flight is not handed back over it.

use ados_protocol::pilot::Owner;

use super::harness::World;
use crate::core::Reply;
use crate::liftoff::Stop;
use crate::modes::copter;

/// Armed on the ground in GUIDED, the setup wizard lifting off.
fn lifting() -> World {
    let mut w = World::new();
    w.armed = true;
    w.mode = copter::GUIDED;
    w.run(200);
    w.p.auth.enter_tuning().expect("tuning granted");
    w.p.setup_lift.report(true);
    w.sent.clear();
    w
}

#[test]
fn a_stop_on_the_ground_waits_for_the_wizard_to_spin_down() {
    for action in ["pause", "land", "rth", "take_control"] {
        let mut w = lifting();
        assert_eq!(w.p.setup_lift.stop(), None);
        let r = w.action(action);
        assert!(matches!(&r, Reply::Action(a) if a.ok), "{action}: {r:?}");
        w.run(500);
        assert_eq!(w.p.setup_lift.stop(), Some(Stop::Operator), "{action}");
        assert_eq!(w.p.owner(), Owner::Tuning, "{action}");
        assert_eq!(w.mode, copter::GUIDED, "{action}: no mode over it");
        assert!(w.last_setpoint().is_none(), "{action}: no hold over it");
        // Spun down and disarmed, the wizard ends the flight.
        w.p.setup_lift.report(false);
        w.armed = false;
        w.run(100);
        w.p.exit_tuning(w.now);
        assert_eq!(w.p.owner(), Owner::Idle, "{action}");
        assert_eq!(w.p.setup_lift.stop(), None, "{action}");
    }
}

/// The stop crosses the lift-off: what the operator asked for is flown as
/// soon as the wizard hands back.
#[test]
fn a_stop_that_comes_too_late_is_flown_in_the_air() {
    for (action, mode) in [
        ("land", copter::LAND),
        ("rth", copter::SMART_RTL),
        ("pause", copter::GUIDED),
    ] {
        let mut w = lifting();
        w.agl = None;
        assert!(matches!(w.action(action), Reply::Action(a) if a.ok));
        w.p.setup_lift.report(false);
        w.landed = false;
        w.pos[2] = -1.0;
        // Past the last rangefinder reading's age: Land is the FC's.
        w.run(600);
        w.p.exit_tuning(w.now);
        w.run(100);
        assert_eq!(w.mode, mode, "{action}");
    }
}

#[test]
fn off_the_ground_a_stop_ends_the_tuning_flight_at_once() {
    let mut w = lifting();
    w.p.setup_lift.report(false);
    w.landed = false;
    w.pos[2] = -3.0;
    w.run(100);
    assert!(matches!(w.action("pause"), Reply::Action(a) if a.ok));
    assert_eq!(w.p.owner(), Owner::Pilot);
}

#[test]
fn a_kill_never_waits_for_the_wizard() {
    let mut w = lifting();
    w.action("kill");
    assert!(!w.armed);
    assert_ne!(w.p.owner(), Owner::Tuning);
}

#[test]
fn a_lost_link_stops_the_wizards_lift_off() {
    let mut w = lifting();
    w.p.settings.pilot.rc_receiver = ados_protocol::pilot::RcReceiver::Absent;
    w.p.settings.pilot.link_loss_s = 2;
    // The operator's surface was there, and is gone. The FC already counts
    // the vehicle as off the ground.
    w.req(ados_protocol::pilot::Request::Hb { src: "mc".into() });
    w.landed = false;
    w.run(3000);
    assert_eq!(w.p.setup_lift.stop(), Some(Stop::Link));
    assert_eq!(w.p.owner(), Owner::Tuning);
    assert_eq!(w.mode, copter::GUIDED);
}
