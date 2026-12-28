//! Two aircraft of one swarm, each flown by its own pilot, sent across each
//! other's way at one height so that both would be at the crossing at once.
//! All each knows of the other is its beacon, twice a second.

use ados_pilot::fleet_feed::FleetFrame;
use ados_protocol::mavlink::ardupilotmega::{MavMessage, GLOBAL_POSITION_INT_DATA};
use ados_protocol::pilot::{Owner, Request};
use ados_swarm::{GeoOrigin, ModePrecedence, Ned, SwarmMode, SwarmNeighbor, SwarmTable};

use crate::scenarios::launch_to_hold;
use crate::sim::Sim;

/// The least distance the swarm keeps between aircraft, m.
pub const HARD_M: f32 = 3.0;
const ALT_M: f32 = 5.0;
/// Each flies this far, the crossing half way, m.
const LEG_M: f32 = 30.0;
/// Ticks of 20 ms between two beacons.
const BEACON_TICKS: u64 = 25;
/// Within this of its goal a flight is done, m.
const REACH_M: f32 = 2.0;
const TIMEOUT_TICKS: u64 = 90 * 50;

/// One aircraft, its home `at` north and east of the first one's.
struct Member {
    s: Sim,
    slot: u8,
    at: [f32; 2],
    goal: [f32; 2],
}

impl Member {
    /// Airborne in the pilot's hold, then sent to `goal` (its own frame).
    fn new(seed: u64, slot: u8, at: [f32; 2], goal: [f32; 2]) -> Self {
        let mut s = Sim::new("crossing", seed, |_| {});
        s.boot();
        launch_to_hold(&mut s, ALT_M);
        Self { s, slot, at, goal }
    }

    fn go(&mut self) {
        let [n, e] = self.goal;
        let r = self.s.request(Request::Goto {
            n,
            e,
            d: -ALT_M,
            yaw: None,
        });
        assert_eq!(self.s.p.owner(), Owner::Goto, "goto refused: {r:?}");
    }

    /// Where it is in the first one's frame.
    fn place(&self) -> [f32; 3] {
        let t = self.s.fc.truth();
        [t[0] + self.at[0], t[1] + self.at[1], t[2]]
    }

    fn geo(&self) -> (f64, f64, f64) {
        let [n, e, d] = self.place().map(f64::from);
        GeoOrigin::new(12.9, 77.6, 900.0).to_geo(Ned::new(n, e, d))
    }

    fn there(&self) -> bool {
        let t = self.s.fc.truth();
        (t[0] - self.goal[0]).hypot(t[1] - self.goal[1]) <= REACH_M
    }

    fn beacon(&self) -> SwarmNeighbor {
        let (lat, lon, alt) = self.geo();
        let [vn, ve, vd] = self.s.fc.vel.map(f64::from);
        SwarmNeighbor {
            slot: self.slot,
            device_id: None,
            seq_ms: 0,
            lat: Some(lat),
            lon: Some(lon),
            alt_msl_m: Some(alt),
            vx_ms: Some(vn),
            vy_ms: Some(ve),
            vz_ms: Some(vd),
            heading_deg: None,
            armed: true,
            airborne: true,
            guided: true,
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
            sender_id: format!("{:016x}", self.slot),
        }
    }

    /// The FC says where it is on the earth, and `other`'s beacon arrives.
    fn hear(&mut self, other: SwarmNeighbor) {
        let (lat, lon, alt) = self.geo();
        self.s
            .fc_frame(MavMessage::GLOBAL_POSITION_INT(GLOBAL_POSITION_INT_DATA {
                lat: (lat * 1e7).round() as i32,
                lon: (lon * 1e7).round() as i32,
                alt: (alt * 1e3).round() as i32,
                ..Default::default()
            }));
        let table = SwarmTable {
            slot: Some(self.slot),
            sender_id: Some(format!("{:016x}", self.slot)),
            fleet_key_bound: Some(true),
            neighbors: vec![other],
            ..SwarmTable::default()
        };
        let frame = FleetFrame {
            table,
            hard_m: HARD_M,
        };
        self.s.p.on_fleet(frame, self.s.now);
    }
}

/// Fly the crossing; the nearest the two came, m, and whether both arrived.
pub fn crossing(seed: u64) -> (f32, bool) {
    let half = LEG_M / 2.0;
    let mut a = Member::new(seed, 1, [0.0; 2], [LEG_M, 0.0]);
    let mut b = Member::new(seed + 100, 2, [half, -half], [0.0, LEG_M]);
    let mut nearest = f32::INFINITY;
    for k in 0..TIMEOUT_TICKS {
        if k % BEACON_TICKS == 0 {
            let (from_a, from_b) = (a.beacon(), b.beacon());
            a.hear(from_b);
            b.hear(from_a);
        }
        if k == 0 {
            a.go();
            b.go();
        }
        a.s.step();
        b.s.step();
        let (p, q) = (a.place(), b.place());
        nearest = nearest.min((p[0] - q[0]).hypot(p[1] - q[1]));
        if a.there() && b.there() {
            return (nearest, true);
        }
    }
    (nearest, false)
}
