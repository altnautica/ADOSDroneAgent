//! The final limiter flown: whoever owns motion keeps every tracked person,
//! the geofence, the floor and the ceiling, in every direction at once.

use ados_protocol::pilot::{AvoidMode, Goal, GoalKind, Owner, Request, VelMode};
use serde_json::json;

use super::harness::{one_return, World};
use crate::core::Reply;
use crate::events::TOPIC_DETECTION;
use crate::modes::copter;

/// The distance kept from a person the camera tracks (2.5 m, 0.3 m of room
/// and twice its 0.3 m sigma).
const KEEP: f32 = 3.4;

/// The people at `at` (north, east) as the camera's tracker places them, in
/// that order.
fn see(w: &mut World, at: &[[f32; 2]]) {
    let dets: Vec<_> = at
        .iter()
        .enumerate()
        .map(|(i, p)| {
            json!({"class_label": "person", "confidence": 0.9, "track_id": 10 + i,
                   "track_state": "confirmed", "world_pos": [p[1], p[0], 0.0]})
        })
        .collect();
    let batch = json!({"v": 4, "model_id": "person", "camera_id": "front", "detections": dets});
    w.p.on_feed(TOPIC_DETECTION, &batch, w.now);
}

/// The last setpoint's velocity.
fn sent(w: &World) -> [f32; 3] {
    let sp = w.last_setpoint().expect("a setpoint");
    [sp.vx, sp.vy, sp.vz]
}

fn hold_reason(w: &World) -> Option<String> {
    w.p.state(w.now).hold_reason
}

/// A copter in GUIDED flying its setpoints.
fn flying() -> World {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    w.fly = true;
    w
}

/// Between two people the vehicle is never flown at either, whichever the
/// tracker lists last: off the middle it settles where both are as clear as
/// they can be.
#[test]
fn between_two_people_the_last_one_listed_does_not_win() {
    for flip in [false, true] {
        let mut w = flying();
        w.action("take_control");
        w.pos[0] = 0.8;
        let mut two = [[2.0, 0.0], [-2.0, 0.0]];
        if flip {
            two.reverse();
        }
        for _ in 0..200 {
            see(&mut w, &two);
            w.input([0.0; 4]);
            w.run(20);
        }
        let nearest = (2.0 - w.pos[0].abs()).hypot(w.pos[1]);
        assert!(
            nearest >= 1.8,
            "flip {flip}: {nearest:.2} m from one of them"
        );
    }
}

/// How each owner asks nothing: the vehicle stands where it is.
fn stand(w: &mut World, owner: Owner) {
    match owner {
        Owner::Pilot => {}
        Owner::Swarm => {
            w.req(Request::SwarmGoal {
                vn: 0.0,
                ve: 0.0,
                vd: 0.0,
                yaw: None,
            });
        }
        Owner::Goto => {
            w.req(Request::Goto {
                n: w.pos[0],
                e: w.pos[1],
                d: w.pos[2] - 5.0,
                yaw: None,
            });
        }
        Owner::Skill => {
            let id = w.lease();
            let mut g = Goal::new(GoalKind::Position, w.pos, 6.0);
            g.vel_mode = VelMode::Command;
            w.req(Request::Goal {
                lease_id: id,
                goal: g,
            });
        }
        other => panic!("{other:?}"),
    }
}

/// A person 2 m ahead of a standing vehicle: every owner backs away alike,
/// with or without a lidar.
#[test]
fn every_owner_backs_away_from_a_person_alike() {
    for lidar in [true, false] {
        for (owner, sticks) in [
            (Owner::Pilot, true),
            (Owner::Pilot, false),
            (Owner::Swarm, false),
            (Owner::Skill, false),
            (Owner::Goto, false),
        ] {
            // Fly Here and a skill wait for an obstacle sensor.
            if matches!(owner, Owner::Goto | Owner::Skill) && !lidar {
                continue;
            }
            let mut w = if lidar {
                World::new()
            } else {
                World::without_lidar()
            };
            w.airborne(copter::GUIDED);
            // A hold owned by the pilot, then the owner that takes over.
            if lidar {
                let id = w.lease();
                w.req(Request::LeaseRelease { lease_id: id });
            }
            assert_eq!(w.p.owner(), Owner::Pilot);
            if sticks {
                w.input([0.0; 4]);
            }
            stand(&mut w, owner);
            assert_eq!(w.p.owner(), owner, "lidar {lidar}");
            see(&mut w, &[[2.0, 0.0]]);
            if sticks {
                w.input([0.0; 4]);
            }
            w.run(20);
            let v = sent(&w);
            assert!(
                (v[0] + (KEEP - 2.0)).abs() < 0.05 && v[1].abs() < 1e-3,
                "{owner:?}, sticks {sticks}, lidar {lidar}: {v:?}"
            );
        }
    }
}

/// An obstacle inside the hard stop ahead and a person walking up from
/// ahead: the vehicle still backs away at the person's pace, not at the
/// obstacle push's half metre a second.
#[test]
fn the_hard_stop_does_not_slow_the_escape_from_a_person() {
    let mut w = World::new();
    w.p.settings.pilot.avoid = AvoidMode::Brake;
    w.airborne(copter::GUIDED);
    let id = w.lease();
    let goal = |w: &mut World| {
        let g = Goal::new(GoalKind::Position, w.pos, 6.0);
        w.req(Request::Goal {
            lease_id: id,
            goal: g,
        });
    };
    w.scan_ranges = one_return(0, 0.8);
    for k in 0..20 {
        goal(&mut w);
        see(&mut w, &[[4.0 - 0.14 * k as f32, 0.3]]);
        w.run(100);
    }
    let v = sent(&w);
    assert!(v[0] <= -1.3, "escapes at {:.2} m/s", -v[0]);
}

/// The operator's sticks with avoidance switched off fly as pointed; every
/// autonomous owner still keeps the person.
#[test]
fn sticks_with_avoidance_off_fly_where_they_point() {
    let mut w = flying();
    w.p.settings.pilot.avoid = AvoidMode::Off;
    w.action("take_control");
    for _ in 0..20 {
        see(&mut w, &[[2.0, 0.0]]);
        w.input([0.0; 4]);
        w.run(20);
    }
    assert!(sent(&w)[0].abs() < 1e-3, "{:?}", sent(&w));
}

/// A landing waits over a person and says so; the second Land goes down.
#[test]
fn a_landing_waits_for_a_person_until_land_is_repeated() {
    for sticks in [false, true] {
        let mut w = World::new();
        w.airborne_at(copter::GUIDED, [0.0, 0.0, -4.0]);
        w.action("take_control");
        let tick = |w: &mut World| {
            see(w, &[[1.0, 0.0]]);
            if sticks {
                w.input([0.0; 4]);
            }
            w.run(20);
        };
        w.action("land");
        for _ in 0..50 {
            tick(&mut w);
            assert!(sent(&w)[2] <= 1e-3, "sticks {sticks}: descends onto them");
        }
        assert_eq!(hold_reason(&w).as_deref(), Some("person-near"));
        w.action("land");
        for _ in 0..50 {
            tick(&mut w);
        }
        assert!(sent(&w)[2] > 0.3, "sticks {sticks}: {:?}", sent(&w));
        // A new landing waits for people again.
        w.action("pause");
        tick(&mut w);
        w.action("land");
        tick(&mut w);
        tick(&mut w);
        assert!(sent(&w)[2] <= 1e-3, "sticks {sticks}");
    }
}

/// A low battery's landing does not wait.
#[test]
fn a_low_battery_landing_goes_down_beside_a_person() {
    let mut w = World::new();
    w.airborne_at(copter::GUIDED, [0.0, 0.0, -4.0]);
    w.action("take_control");
    w.action("land");
    w.p.fs.low_batt_action = Some("land");
    w.p.fs.low_batt_cancelled = true;
    for _ in 0..50 {
        see(&mut w, &[[1.0, 0.0]]);
        w.run(20);
    }
    assert!(sent(&w)[2] > 0.3, "{:?}", sent(&w));
}

/// A launch is refused with a person beside the vehicle.
#[test]
fn no_launch_beside_a_person() {
    let mut w = World::new();
    w.run(100);
    see(&mut w, &[[1.5, 0.0]]);
    let r = w.action("takeoff");
    assert!(
        matches!(&r, Reply::Action(a) if a.err.as_deref() == Some("person_near")),
        "{r:?}"
    );
    see(&mut w, &[[6.0, 0.0]]);
    w.run(4_000);
    let r = w.action("takeoff");
    assert!(
        matches!(&r, Reply::Action(a) if a.err.as_deref() != Some("person_near")),
        "{r:?}"
    );
}

/// Full stick at the geofence slows to a stop short of it instead of
/// crossing it and stopping after.
#[test]
fn full_stick_stops_inside_the_fence() {
    let mut w = flying();
    w.p.settings.pilot.max_dist_m = 60.0;
    w.action("take_control");
    w.stick([0.0; 4], 600);
    let mut fastest = 0.0f32;
    for _ in 0..1_500 {
        w.input([0.0, 1.0, 0.0, 0.0]);
        w.run(20);
        fastest = fastest.max(w.vel[0]);
        assert!(w.pos[0] <= 60.0, "crossed the fence at {:.2}", w.pos[0]);
    }
    assert!(fastest > 5.0, "never at speed: {fastest:.1}");
    assert!(w.pos[0] > 58.5, "stopped {:.1} m short", 60.0 - w.pos[0]);
}

/// Full down stick slows into the floor from the speed flown, and full up
/// into the ceiling: a vertical loop 0.5 s behind its setpoint passes
/// neither by more than a hand's width.
#[test]
fn vertical_sticks_stop_at_the_floor_and_the_ceiling() {
    let mut w = World::new();
    w.p.settings.pilot.max_alt_agl_m = 20.0;
    w.airborne_at(copter::GUIDED, [0.0, 0.0, -12.0]);
    w.action("take_control");
    w.stick([0.0; 4], 600);
    let mut lowest = f32::INFINITY;
    let mut highest = 0.0f32;
    let mut fly = |w: &mut World, thr: f32, ms: u64| {
        for _ in 0..ms / 20 {
            w.input([0.0, 0.0, thr, 0.0]);
            w.run(20);
            if w.p.owner() != Owner::Pilot {
                return;
            }
            let vz = sent(w)[2];
            w.vel[2] += (vz - w.vel[2]) * 0.02 / 0.5;
            w.pos[2] += w.vel[2] * 0.02;
            w.agl = Some(-w.pos[2]);
            lowest = lowest.min(-w.pos[2]);
            highest = highest.max(-w.pos[2]);
        }
    };
    fly(&mut w, 1.0, 15_000);
    fly(&mut w, -0.8, 40_000);
    assert!(
        highest > 19.5 && highest <= 20.1,
        "topped at {highest:.2} m"
    );
    assert!((0.4..0.7).contains(&lowest), "bottomed at {lowest:.2} m");
}

/// A swarm goal flies inside the floor, the ceiling and the fence too.
#[test]
fn a_swarm_goal_keeps_the_floor_and_the_fence() {
    let mut w = World::new();
    w.p.settings.pilot.max_dist_m = 20.0;
    w.airborne_at(copter::GUIDED, [19.9, 0.0, -0.6]);
    let id = w.lease();
    w.req(Request::LeaseRelease { lease_id: id });
    for _ in 0..20 {
        w.req(Request::SwarmGoal {
            vn: 4.0,
            ve: 0.0,
            vd: 3.0,
            yaw: None,
        });
        w.run(20);
    }
    assert_eq!(w.p.owner(), Owner::Swarm);
    let v = sent(&w);
    assert!(v[0] <= 0.1 && v[2] <= 0.2, "{v:?}");
}

/// A goal that is not a number never reaches the FC, and the next good one
/// flies.
#[test]
fn a_goal_that_is_not_a_number_moves_nothing() {
    let mut w = flying();
    let id = w.lease();
    let mut bad = Goal::new(GoalKind::Position, [f32::NAN, 0.0, f32::NAN], 5.0);
    (bad.vn, bad.vd, bad.yaw) = (f32::NAN, f32::NAN, Some(f32::NAN));
    for _ in 0..10 {
        w.req(Request::Goal {
            lease_id: id,
            goal: bad.clone(),
        });
        w.run(100);
        let sp = w.last_setpoint().unwrap();
        for x in [
            sp.x, sp.y, sp.z, sp.vx, sp.vy, sp.vz, sp.afx, sp.afy, sp.yaw,
        ] {
            assert!(x.is_finite(), "{sp:?}");
        }
        assert!((sp.z + 5.0).abs() < 0.05 && sp.vx.abs() < 1e-3, "{sp:?}");
    }
    for _ in 0..40 {
        w.goal(id, 10.0, 0.0);
        w.run(100);
    }
    assert!(w.pos[0] > 1.0, "flies again: {:.2}", w.pos[0]);
}
