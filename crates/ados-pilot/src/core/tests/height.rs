//! Heights over ground the rangefinder lost sight of, and a heading the FC
//! stopped sending: neither is guessed.

use ados_protocol::mavlink::ardupilotmega::MavMessage;
use ados_protocol::pilot::{Goal, GoalKind, Owner, Request, VelMode};

use super::harness::{World, FC_COMP, FC_SYS};
use crate::fc::MASK_VELOCITY;
use crate::modes::copter;

/// A copter at `h` m over ground at d 0, holding a lease.
fn leased(h: f32) -> (World, u64) {
    let mut w = World::new();
    w.airborne_at(copter::GUIDED, [0.0, 0.0, -h]);
    w.fly = true;
    let id = w.lease();
    (w, id)
}

fn goal(w: &mut World, id: u64, n: f32, vn: f32, d: f32) {
    let mut g = Goal::new(GoalKind::Follow, [n, 0.0, d], 8.0);
    g.vn = vn;
    g.vel_mode = VelMode::Command;
    w.req(Request::Goal {
        lease_id: id,
        goal: g,
    });
}

/// The rangefinder drops out for 2 s while the vehicle flies from flat
/// ground onto ground 10 m higher, a skill holding 3 m over what it is told:
/// the setpoint never descends, and the height is flown again once a range
/// says where the ground is.
#[test]
fn a_dropout_over_rising_ground_never_descends() {
    let (mut w, id) = leased(12.0);
    // Blind from tick 50 to 150; the ground steps up 10 m under it at 60.
    for k in 0..300u64 {
        let blind = (50..150).contains(&k);
        let ground_up = if k >= 60 { 10.0 } else { 0.0 };
        w.agl = (!blind).then_some(-w.pos[2] - ground_up);
        if k % 5 == 0 {
            // As a skill reads it: 12 m over the published height's ground.
            let s = w.p.state(w.now);
            let d = w.pos[2] + s.agl_m.expect("a height") as f32 - 12.0;
            let n = w.pos[0] + 5.0;
            goal(&mut w, id, n, 6.0, d);
        }
        let before = w.last_setpoint().map(|s| s.z);
        w.run(20);
        let sp = w.last_setpoint().unwrap();
        if let Some(b) = before.filter(|_| k > 1) {
            assert!(sp.z <= b + 0.02, "tick {k}: {b:.2} -> {:.2}", sp.z);
        }
        assert!(sp.vz <= 1e-3, "tick {k}: descends at {:.2}", sp.vz);
        w.pos[2] += (sp.z - w.pos[2]).clamp(-0.06, 0.06);
        if blind && k > 80 {
            assert_eq!(
                w.p.state(w.now).agl_source.as_deref(),
                Some("held"),
                "tick {k}"
            );
        }
    }
    assert!(w.pos[0] > 10.0, "flew {:.1} m", w.pos[0]);
    let agl = -w.pos[2] - 10.0;
    assert!(agl > 5.0, "climbs back over the higher ground: {agl:.1} m");
}

/// Once the ground was last measured 20 m back a goal that asks to descend
/// keeps its height and says why; a new range lets it down.
#[test]
fn a_height_measured_too_far_back_holds_the_descent() {
    let (mut w, id) = leased(10.0);
    goal(&mut w, id, 60.0, 4.0, -10.0);
    w.run(200);
    w.agl = None;
    while w.pos[0] < 25.0 {
        let n = w.pos[0] + 5.0;
        goal(&mut w, id, n, 4.0, -10.0);
        w.run(100);
    }
    assert_eq!(w.p.state(w.now).hold_reason, None, "level flight goes on");
    for _ in 0..20 {
        let n = w.pos[0] + 5.0;
        goal(&mut w, id, n, 4.0, -4.0);
        w.run(100);
        let sp = w.last_setpoint().unwrap();
        assert!(sp.z <= -10.0 + 0.05 && sp.vz <= 0.0, "{:.2}", sp.z);
    }
    let s = w.p.state(w.now);
    assert_eq!(s.hold_reason.as_deref(), Some("height-unknown"));
    w.agl = Some(10.0);
    let n = w.pos[0];
    goal(&mut w, id, n, 0.0, -4.0);
    w.run(100);
    assert!((w.last_setpoint().unwrap().z + 4.0).abs() < 0.05);
    assert_eq!(w.p.state(w.now).hold_reason, None);
}

/// A 12 m rangefinder is believed to its own reach: a follow at 10 m reads
/// the ground, not the height above home.
#[test]
fn a_range_counts_to_the_sensors_own_reach() {
    let mut w = World::new();
    w.airborne_at(copter::GUIDED, [0.0, 0.0, -10.0]);
    w.agl = Some(11.0);
    w.run(100);
    let s = w.p.state(w.now);
    assert_eq!(
        (s.agl_m, s.agl_source.as_deref()),
        (Some(11.0), Some("rangefinder"))
    );
}

/// Run `ms` with fresh positions and no ATTITUDE.
fn run_blind(w: &mut World, ms: u64, axes: Option<[f32; 4]>) {
    let end = w.now + ms;
    while w.now < end {
        w.now += 20;
        if let Some(a) = axes {
            w.input(a);
        }
        for m in [w.heartbeat(), local(w)] {
            w.p.on_fc(FC_SYS, FC_COMP, &m, w.now);
        }
        w.p.tick(w.now);
        w.collect();
    }
}

fn local(w: &World) -> MavMessage {
    use ados_protocol::mavlink::ardupilotmega::LOCAL_POSITION_NED_DATA;
    MavMessage::LOCAL_POSITION_NED(LOCAL_POSITION_NED_DATA {
        x: w.pos[0],
        y: w.pos[1],
        z: w.pos[2],
        ..Default::default()
    })
}

/// ATTITUDE stops while the position stays fresh, the nose east: neither
/// the sticks, a hold nor a goal flies as if it pointed north.
#[test]
fn a_stale_heading_stops_the_vehicle_and_never_turns_it_north() {
    for owner in [Owner::Pilot, Owner::Skill] {
        let mut w = World::new();
        w.yaw = std::f32::consts::FRAC_PI_2;
        w.airborne(copter::GUIDED);
        w.p.settings.pilot.avoid = ados_protocol::pilot::AvoidMode::Off;
        w.action("take_control");
        w.stick([0.0; 4], 600);
        let axes = (owner == Owner::Pilot).then_some([0.0, 0.8, 0.0, 0.0]);
        if owner == Owner::Skill {
            let id = w.p.auth.grant(
                ados_protocol::pilot::Holder {
                    plugin_id: "com.example.follow".into(),
                    skill_id: "follow-me".into(),
                },
                w.now,
            );
            goal(&mut w, id.expect("granted"), 20.0, 2.0, -5.0);
        }
        run_blind(&mut w, 800, axes);
        w.sent.clear();
        run_blind(&mut w, 1_000, axes);
        let blind: Vec<_> = w
            .sent
            .iter()
            .filter_map(|m| match m {
                MavMessage::SET_POSITION_TARGET_LOCAL_NED(s) => Some(s),
                _ => None,
            })
            .collect();
        assert!(!blind.is_empty(), "{owner:?}: nothing sent");
        for sp in blind.iter().skip(15) {
            assert_eq!(sp.type_mask.bits(), MASK_VELOCITY, "{owner:?}: {sp:?}");
            assert_eq!([sp.vx, sp.vy, sp.vz, sp.yaw_rate], [0.0; 4], "{owner:?}");
        }
        let s = w.p.state(w.now);
        assert_eq!(
            s.hold_reason.as_deref(),
            Some("attitude-stale"),
            "{owner:?}"
        );
        // Heard again: the reason goes, and the sticks fly east.
        w.fly = true;
        for _ in 0..50 {
            if let Some(a) = axes {
                w.input(a);
            }
            w.run(20);
        }
        assert_ne!(
            w.p.state(w.now).hold_reason.as_deref(),
            Some("attitude-stale")
        );
        if owner == Owner::Pilot {
            assert!(w.vel[1] > 0.5 && w.vel[0].abs() < 0.05, "{:?}", w.vel);
        }
    }
}
