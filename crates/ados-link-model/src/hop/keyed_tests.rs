use super::*;
use crate::hop::caps::{
    device_id_hash, slot_clock_us, slot_clock_us_at, CapsExchange, LocalCaps, RadioCaps,
    CAPS_FRESH, FLAG_PEER_HEARD,
};

#[test]
fn siphash_matches_the_reference_vector() {
    // Key 00..0f, message 00..0e: the SipHash paper's published output.
    let key: [u8; 16] = core::array::from_fn(|i| i as u8);
    let msg: Vec<u8> = (0..15).collect();
    assert_eq!(siphash24(&key, &msg), 0xa129_ca61_49be_45e5);
    assert_eq!(siphash24(&key, &[]), 0x726f_db47_dd0e_0e31);
}

fn schedule(pair: u8) -> KeyedSchedule {
    KeyedSchedule::new(
        schedule_key(&[pair; 32]),
        &[165, 149, 157, 153, 161, 149],
        20,
    )
    .unwrap()
}

#[test]
fn every_round_visits_each_channel_once() {
    let s = schedule(1);
    assert_eq!(s.channels(), &[149, 153, 157, 161, 165]);
    for round in 0..50 {
        let mut order = s.round_order(round);
        order.sort_unstable();
        assert_eq!(order, s.channels());
    }
}

#[test]
fn both_ends_draw_the_same_order_and_another_key_draws_another() {
    let (a, b) = (schedule(1), schedule(1));
    let walk = |s: &KeyedSchedule| (0..100).map(|slot| s.channel(slot)).collect::<Vec<_>>();
    assert_eq!(walk(&a), walk(&b));
    assert_ne!(walk(&a), walk(&schedule(2)));
    // The order changes between rounds rather than repeating one permutation.
    assert!((1..20).any(|r| a.round_order(r) != a.round_order(0)));
}

#[test]
fn slots_follow_the_clock() {
    let s = schedule(1);
    assert_eq!(s.slot_us(), 20_000);
    assert_eq!(s.slot_at(39_999), 1);
    assert_eq!(s.slot_at(40_000), 2);
    assert_eq!(s.until_end(2, 40_000), Duration::from_millis(20));
    assert_eq!(s.until_end(2, 45_000), Duration::from_millis(15));
    assert_eq!(s.until_end(2, 61_000), Duration::ZERO);
}

#[test]
fn a_set_too_small_does_not_hop_and_slots_are_clamped() {
    assert!(KeyedSchedule::new([0; 16], &[149, 149], 20).is_none());
    let s = KeyedSchedule::new([0; 16], &[149, 153], 1).unwrap();
    assert_eq!(s.slot_us(), u64::from(SLOT_MS_MIN) * 1_000);
}

/// The ground's slot clock runs this far ahead of the drone's here.
const GROUND_AHEAD_US: u64 = 7_654_321;

/// One end of a simulated link: its exchange, its start rule, and when its
/// adverts begin.
struct End {
    name: &'static str,
    clock_ahead_us: u64,
    first_advert_ms: u64,
    exchange: CapsExchange,
    start: KeyedStart,
    started_slot: Option<u64>,
}

impl End {
    fn new(name: &'static str, clock_ahead_us: u64, first_advert_ms: u64) -> Self {
        let exchange = CapsExchange::new(name);
        exchange.enable_keyed();
        Self {
            name,
            clock_ahead_us,
            first_advert_ms,
            exchange,
            start: KeyedStart::default(),
            started_slot: None,
        }
    }

    /// The advert this end sends at `now`.
    fn advert(&self, now: Instant) -> RadioCaps {
        let local = LocalCaps {
            widths: 0b0_0100,
            ldpc: false,
            stbc: false,
            max_nss: 1,
            hop_us: 2_000,
        };
        let clock = slot_clock_us_at(now) + self.clock_ahead_us;
        let mut caps = RadioCaps::advertise(&local, device_id_hash(self.name), clock);
        caps.flags |= self.exchange.keyed_flags(now);
        caps
    }

    /// Run the start rule at `now` on the drone's clock, read through
    /// `offset_us` where this is the ground.
    fn step(&mut self, s: &KeyedSchedule, now: Instant, offset_us: i64) {
        let clock = (slot_clock_us_at(now) as i64 + offset_us) as u64;
        let phase = self
            .start
            .step(s, now, clock, self.exchange.keyed_ready_at(now));
        if phase == KeyedPhase::Hop && self.started_slot.is_none() {
            self.started_slot = Some(s.slot_at(clock));
        }
    }
}

/// Run both ends for 4 s in 1 ms steps, each advertising every 100 ms from its
/// first advert on; the slots each starts hopping on.
fn start_slots(drone_ms: u64, ground_ms: u64, delay_ms: u64) -> (Option<u64>, Option<u64>) {
    let s = schedule(1);
    slot_clock_us();
    let t0 = Instant::now();
    let mut drone = End::new("drone", 0, drone_ms);
    let mut ground = End::new("ground", GROUND_AHEAD_US, ground_ms);
    let mut air: Vec<(u64, bool, RadioCaps)> = Vec::new();
    for ms in 0..4_000 {
        let now = t0 + Duration::from_millis(ms);
        for (end, to_ground) in [(&drone, true), (&ground, false)] {
            if ms >= end.first_advert_ms && (ms - end.first_advert_ms) % 100 == 0 {
                air.push((ms + delay_ms, to_ground, end.advert(now)));
            }
        }
        air.retain(|(at, to_ground, caps)| {
            if *at == ms {
                let to = if *to_ground { &ground } else { &drone };
                to.exchange.observe(*caps, now);
            }
            *at > ms
        });
        drone.step(&s, now, 0);
        if let Some(offset) = ground.exchange.peer_clock_offset_us(now) {
            ground.step(&s, now, offset);
        }
    }
    (drone.started_slot, ground.started_slot)
}

#[test]
fn two_ends_whose_adverts_begin_a_second_apart_start_on_the_same_slot() {
    for phase in [0, 7, 33, 50, 99] {
        for (drone_ms, ground_ms) in [(0, 1_000 + phase), (1_000 + phase, 0)] {
            let (drone, ground) = start_slots(drone_ms, ground_ms, 0);
            assert!(drone.is_some(), "drone {drone_ms} ground {ground_ms}");
            assert_eq!(drone, ground, "drone {drone_ms} ground {ground_ms}");
        }
    }
}

#[test]
fn air_delay_moves_the_start_by_at_most_one_slot() {
    for phase in (0..100).step_by(9) {
        let (drone, ground) = start_slots(0, 1_000 + phase, 2);
        let (drone, ground) = (drone.unwrap(), ground.unwrap());
        assert!(drone.abs_diff(ground) <= 1, "{drone} {ground}");
    }
}

#[test]
fn hopping_waits_for_the_lead_and_stops_with_readiness() {
    let s = schedule(1);
    let ready = Instant::now();
    let at = |ms| ready + Duration::from_millis(ms);
    let mut start = KeyedStart::default();
    // The drone's clock read 1 005 ms at readiness: 1 505 rounds up to 1 520.
    assert_eq!(
        start.step(&s, at(100), 1_105_000, Some(ready)),
        KeyedPhase::Home(Some(Duration::from_millis(415)))
    );
    assert_eq!(
        start.step(&s, at(515), 1_520_000, Some(ready)),
        KeyedPhase::Hop
    );
    // A re-read clock a little behind does not take a started hopper home.
    assert_eq!(
        start.step(&s, at(516), 1_519_000, Some(ready)),
        KeyedPhase::Hop
    );
    // A new readiness starts over; none goes home.
    assert!(matches!(
        start.step(&s, at(600), 1_605_000, Some(at(600))),
        KeyedPhase::Home(Some(_))
    ));
    assert_eq!(
        start.step(&s, at(601), 1_606_000, None),
        KeyedPhase::Home(None)
    );
}

#[test]
fn a_silent_peer_ends_the_simulated_hop() {
    let s = schedule(1);
    slot_clock_us();
    let t0 = Instant::now();
    let (mut drone, ground) = (End::new("drone", 0, 0), End::new("ground", 0, 0));
    ground.exchange.observe(drone.advert(t0), t0);
    let answer = ground.advert(t0);
    assert_ne!(answer.flags & FLAG_PEER_HEARD, 0);
    drone.exchange.observe(answer, t0);
    drone.advert(t0);
    let hopping = t0 + Duration::from_millis(600);
    drone.step(&s, hopping, 0);
    assert!(drone.start.hopping);
    drone.step(&s, t0 + CAPS_FRESH + Duration::from_millis(1), 0);
    assert!(!drone.start.hopping);
}
