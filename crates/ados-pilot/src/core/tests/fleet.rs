//! The swarm's other aircraft are kept clear of whoever owns motion, a member
//! returns at its slot's height, and every swarm goal is answered.

use ados_protocol::mavlink::ardupilotmega::*;
use ados_protocol::pilot::{ActionResult, MoverKind, Owner, Request};
use ados_swarm::table::SwarmOwn;
use ados_swarm::{GeoOrigin, ModePrecedence, Ned, SwarmMode, SwarmNeighbor, SwarmTable};

use super::harness::{World, FC_COMP, FC_SYS};
use crate::core::Reply;
use crate::fleet_feed::FleetFrame;
use crate::modes::copter;

/// Where the local frame's origin lies.
const ORIGIN: (f64, f64, f64) = (12.9, 77.6, 900.0);
/// The swarm's hard distance, m.
const HARD_M: f32 = 3.0;
/// Ticks of 20 ms between two beacons.
const BEACON_TICKS: u64 = 25;

fn origin() -> GeoOrigin {
    GeoOrigin::new(ORIGIN.0, ORIGIN.1, ORIGIN.2)
}

/// Another aircraft, in the vehicle's local frame.
#[derive(Clone, Copy)]
struct Peer {
    ned: [f32; 3],
    vel: [f32; 3],
    flying: bool,
}

impl Peer {
    fn new(ned: [f32; 3], vel: [f32; 3]) -> Self {
        let flying = true;
        Self { ned, vel, flying }
    }

    fn step(&mut self) {
        for (p, v) in self.ned.iter_mut().zip(self.vel) {
            *p += v * 0.02;
        }
    }

    fn row(&self) -> SwarmNeighbor {
        let [n, e, d] = self.ned.map(f64::from);
        let (lat, lon, alt) = origin().to_geo(Ned::new(n, e, d));
        SwarmNeighbor {
            slot: 2,
            device_id: None,
            seq_ms: 0,
            lat: Some(lat),
            lon: Some(lon),
            alt_msl_m: Some(alt),
            vx_ms: Some(self.vel[0].into()),
            vy_ms: Some(self.vel[1].into()),
            vz_ms: Some(self.vel[2].into()),
            heading_deg: None,
            armed: self.flying,
            airborne: self.flying,
            guided: self.flying,
            emergency: false,
            gps_ok: true,
            full_video: false,
            mode_precedence: ModePrecedence::Hold,
            behaviour: SwarmMode::Hold,
            table_hash: None,
            stop_latched: false,
            stop_epoch: 0,
            return_alt_m: None,
            ghost: false,
            age_ms: 0,
            rssi_dbm: None,
            sender_id: "00000000000000b2".into(),
        }
    }
}

/// A table arrives: `peers`, and the return height of the vehicle's slot.
fn hear(w: &mut World, peers: &[Peer], return_layer_m: Option<f64>) {
    let table = SwarmTable {
        slot: Some(1),
        sender_id: Some("00000000000000a1".into()),
        fleet_key_bound: Some(true),
        own: Some(SwarmOwn {
            airborne: !w.landed,
            alt_msl_m: None,
            behaviour: SwarmMode::Hold,
            table_hash: None,
            return_alt_m: None,
            return_layer_m,
        }),
        neighbors: peers.iter().map(Peer::row).collect(),
        ..SwarmTable::default()
    };
    let hard_m = HARD_M;
    w.p.on_fleet(FleetFrame { table, hard_m }, w.now);
}

/// The FC says where on the earth the vehicle is.
fn place(w: &mut World) {
    let [n, e, d] = w.pos.map(f64::from);
    let (lat, lon, alt) = origin().to_geo(Ned::new(n, e, d));
    let g = MavMessage::GLOBAL_POSITION_INT(GLOBAL_POSITION_INT_DATA {
        lat: (lat * 1e7).round() as i32,
        lon: (lon * 1e7).round() as i32,
        alt: (alt * 1e3).round() as i32,
        ..Default::default()
    });
    w.p.on_fc(FC_SYS, FC_COMP, &g, w.now);
}

/// A copter flying in GUIDED at `pos`.
fn flying(pos: [f32; 3]) -> World {
    let mut w = World::new();
    w.airborne_at(copter::GUIDED, pos);
    w.run(100);
    place(&mut w);
    w
}

fn dist(w: &World, p: &Peer) -> f32 {
    (w.pos[0] - p.ned[0]).hypot(w.pos[1] - p.ned[1])
}

fn answer(r: Reply) -> ActionResult {
    match r {
        Reply::Action(a) => a,
        other => panic!("{other:?}"),
    }
}

fn swarm_goal(w: &mut World, vel: [f32; 3]) -> ActionResult {
    answer(w.req(Request::SwarmGoal {
        vn: vel[0],
        ve: vel[1],
        vd: vel[2],
        yaw: None,
    }))
}

/// One owner asking for motion north (the hold: for none), called every tick.
type Fly = fn(&mut World, u64);
const OWNERS: [(&str, Owner, Fly); 5] = [
    ("sticks", Owner::Pilot, |w, k| {
        if k == 0 {
            w.action("take_control");
        }
        // Centred first: the gate opens.
        let pitch = if k < 40 { 0.0 } else { 1.0 };
        w.input([0.0, pitch, 0.0, 0.0]);
    }),
    ("hold", Owner::Pilot, |w, k| {
        if k == 0 {
            w.action("take_control");
        }
    }),
    ("goto", Owner::Goto, |w, k| {
        if k == 0 {
            w.req(Request::Goto {
                n: 40.0,
                e: 0.0,
                d: -5.0,
                yaw: None,
            });
        }
    }),
    ("skill", Owner::Skill, |w, k| {
        let held = w.p.auth.lease().map(|l| l.id);
        let id = held.unwrap_or_else(|| w.lease());
        if k.is_multiple_of(5) {
            w.goal(id, 40.0, 0.0);
        }
    }),
    ("swarm", Owner::Swarm, |w, k| {
        if k.is_multiple_of(5) {
            swarm_goal(w, [2.0, 0.0, 0.0]);
        }
    }),
];

/// An aircraft flying straight at the vehicle at its height is never nearer
/// than the swarm's hard distance, whoever owns motion.
#[test]
fn a_head_on_neighbour_is_kept_off_whoever_flies() {
    for (name, owner, fly) in OWNERS {
        let mut w = flying([0.0, 0.0, -5.0]);
        w.fly = true;
        let mut peer = Peer::new([25.0, 0.0, -5.0], [-1.5, 0.0, 0.0]);
        for k in 0..1000 {
            if k % BEACON_TICKS == 0 {
                hear(&mut w, &[peer], None);
                w.req(Request::Hb { src: "mc".into() });
            }
            fly(&mut w, k);
            w.run(20);
            peer.step();
            let d = dist(&w, &peer);
            assert!(d >= HARD_M, "{name}: {d:.2} m at tick {k}");
            // The pilot flies all along: no failsafe took the vehicle away.
            assert_eq!(w.mode, copter::GUIDED, "{name} at tick {k}");
            if k == 100 {
                assert_eq!(w.p.owner(), owner, "{name}");
            }
        }
        let movers = w.p.state(w.now).movers;
        assert_eq!(movers.len(), 1, "{name}: {movers:?}");
        assert_eq!(movers[0].kind, MoverKind::Aircraft, "{name}");
    }
}

/// One 20 m over the vehicle changes nothing about its flight.
#[test]
fn a_neighbour_well_above_is_flown_under() {
    let flown = |peers: &[Peer]| {
        let mut w = flying([0.0, 0.0, -5.0]);
        w.fly = true;
        for k in 0..500 {
            if k % BEACON_TICKS == 0 {
                hear(&mut w, peers, None);
            }
            if k % 5 == 0 {
                swarm_goal(&mut w, [2.0, 0.0, 0.0]);
            }
            w.run(20);
        }
        w.pos
    };
    let alone = flown(&[]);
    assert!(alone[0] > 15.0, "flew {alone:?}");
    let over = Peer::new([10.0, 0.0, -25.0], [0.0; 3]);
    assert_eq!(flown(&[over]), alone);
}

/// A neighbour gone silent may be anywhere it could have flown to since: the
/// vehicle backs off as that grows, and stays off.
#[test]
fn a_silent_neighbour_is_kept_ever_further_off() {
    let mut w = flying([0.0, 0.0, -5.0]);
    w.fly = true;
    w.action("take_control");
    let peer = Peer::new([6.0, 0.0, -5.0], [0.0; 3]);
    hear(&mut w, &[peer], None);
    let mut far = Vec::new();
    // The operator watches: nothing else takes the vehicle meanwhile.
    let held = |w: &mut World, s: u32| {
        for _ in 0..s {
            w.req(Request::Hb { src: "mc".into() });
            w.run(1_000);
        }
    };
    for _ in 0..3 {
        far.push(dist(&w, &peer));
        held(&mut w, 5);
    }
    assert!(far[1] > far[0] + 3.0 && far[2] > far[1] + 1.0, "{far:?}");
    held(&mut w, 20);
    let d = dist(&w, &peer);
    assert!(d >= HARD_M + 10.0, "{d:.1} m");
}

/// Neither up into an aircraft over the vehicle nor down onto one under it; a
/// repeated Land goes down all the same.
#[test]
fn the_vertical_leaves_an_aircraft_over_and_under_alone() {
    let vz = |w: &World| w.last_setpoint().expect("a setpoint").vz;
    let mut w = flying([0.0, 0.0, -5.0]);
    let over = Peer::new([0.5, 0.0, -8.0], [0.0; 3]);
    for k in 0..50 {
        if k % BEACON_TICKS == 0 {
            hear(&mut w, &[over], None);
        }
        swarm_goal(&mut w, [0.0, 0.0, -1.0]);
        w.run(20);
        assert!(vz(&w) >= -1e-3, "climbs at {}", vz(&w));
    }

    let mut w = flying([0.0, 0.0, -7.0]);
    let under = Peer::new([0.5, 0.0, -4.0], [0.0; 3]);
    let tick = |w: &mut World, k: u64| {
        if k.is_multiple_of(BEACON_TICKS) {
            hear(w, &[under], None);
        }
        w.run(20);
    };
    tick(&mut w, 0);
    w.action("take_control");
    w.action("land");
    for k in 0..50 {
        tick(&mut w, k);
        assert!(vz(&w) <= 1e-3, "descends at {}", vz(&w));
    }
    let held = w.p.state(w.now).hold_reason;
    assert_eq!(held.as_deref(), Some("aircraft-near"));
    w.action("land");
    for k in 0..50 {
        tick(&mut w, k);
    }
    assert!(vz(&w) > 0.3, "{}", vz(&w));
}

/// No launch beside an armed aircraft; one parked and disarmed there, as a
/// fleet stands before it flies, does not keep it on the ground.
#[test]
fn no_launch_beside_an_armed_aircraft() {
    let refused = |flying: bool| {
        let mut w = World::new();
        w.run(100);
        place(&mut w);
        let mut peer = Peer::new([2.0, 0.0, 0.0], [0.0; 3]);
        peer.flying = flying;
        hear(&mut w, &[peer], None);
        w.run(20);
        answer(w.action("takeoff")).err.as_deref() == Some("aircraft_near")
    };
    assert!(refused(true));
    assert!(!refused(false));
}

/// A member of a swarm whose slot returns at 12 m, flying at `h` m.
fn member(h: f32) -> World {
    let mut w = World::new();
    let home = MavMessage::HOME_POSITION(HOME_POSITION_DATA::default());
    w.p.on_fc(FC_SYS, FC_COMP, &home, w.now);
    hear(&mut w, &[], Some(12.0));
    w.airborne_at(copter::GUIDED, [20.0, 0.0, -h]);
    w.run(100);
    w.action("take_control");
    w
}

/// 20 ms with the vehicle flying the vertical velocity it is sent.
fn rise(w: &mut World) {
    w.run(20);
    if let Some(vz) = w.last_setpoint().map(|s| s.vz) {
        w.pos[2] += vz * 0.02;
        w.agl = Some(-w.pos[2]);
    }
}

/// The return climbs to the slot's height first, then the FC flies its RTL,
/// which keeps that height.
#[test]
fn a_member_climbs_to_its_return_height_then_flies_rtl() {
    let mut w = member(5.0);
    assert!(answer(w.action("rth")).ok);
    assert_eq!(w.set_modes(copter::RTL), 0, "climbs first");
    let mut ticks = 0;
    while w.set_modes(copter::RTL) == 0 {
        rise(&mut w);
        ticks += 1;
        assert!(ticks < 1500, "still at {:.1} m", -w.pos[2]);
    }
    let h = -w.pos[2];
    assert!((11.4..=12.6).contains(&h), "RTL from {h:.1} m");
    w.run(1_000);
    assert_eq!(w.p.owner(), Owner::FcMode);
    assert_eq!(w.set_modes(copter::SMART_RTL), 0);

    // Over its height already: the RTL at once.
    let mut w = member(15.0);
    w.action("rth");
    assert_eq!(w.set_modes(copter::RTL), 1);
}

/// A climb that gains no height, and an RTL the FC refuses, both end in the
/// SmartRTL.
#[test]
fn a_return_that_cannot_climb_or_fly_rtl_retraces_its_path() {
    let mut w = member(5.0);
    w.action("rth");
    w.run(7_000);
    assert_eq!(w.set_modes(copter::SMART_RTL), 0, "time to clear");
    w.run(2_000);
    assert_eq!(w.set_modes(copter::SMART_RTL), 1);
    assert_eq!(w.set_modes(copter::RTL), 0);

    let mut w = member(15.0);
    w.acks = true;
    w.refuse_mode = Some((copter::RTL, MavResult::MAV_RESULT_FAILED, None));
    w.action("rth");
    w.run(2_000);
    assert_eq!(w.set_modes(copter::SMART_RTL), 1);
}

/// The router learns whether each goal is flown.
#[test]
fn a_swarm_goal_is_answered_with_what_the_pilot_does() {
    let mut w = flying([0.0, 0.0, -5.0]);
    let a = swarm_goal(&mut w, [1.0, 0.0, 0.0]);
    assert_eq!((a.name.as_str(), a.ok, a.err), ("swarm.goal", true, None));
    w.action("pause");
    let a = swarm_goal(&mut w, [1.0, 0.0, 0.0]);
    assert_eq!((a.ok, a.err.as_deref()), (false, Some("operator_hold")));
    assert_eq!(w.p.owner(), Owner::Pilot);
    w.action("swarm_resume");
    assert!(swarm_goal(&mut w, [1.0, 0.0, 0.0]).ok);
    assert_eq!(w.p.owner(), Owner::Swarm);
}
