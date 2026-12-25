//! The bus on the simulator's clock: at 4× two peers beacon at 2 Hz of sim
//! time and stay in each other's table for a whole sim minute.

use ados_time::{wire::Tick, Clock, SimFeed};

use super::test_net::{bus, node, start_relay};
use super::*;

const SPEED: u64 = 4;
const SIM_RUN: Duration = Duration::from_secs(60);

/// With the beacon timer on wall time a 4× run beacons a quarter as often
/// per sim second (about 27 a sim minute instead of about 109), and the
/// neighbour table, aged on sim time, sees each peer only every 2.2 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_peers_stay_neighbours_for_a_sim_minute_at_4x() {
    let feed = SimFeed::new();
    let clock = InstantClock::new(Clock::Sim(feed.clone()));
    let driver = tokio::spawn(async move {
        let start = std::time::Instant::now();
        let mut seq = 0u32;
        loop {
            seq += 1;
            let sim_ns = start.elapsed().as_nanos() as u64 * SPEED;
            let tick = Tick {
                flags: 0,
                seq,
                sim_ns,
                grant_ns: sim_ns,
                speed: SPEED as f64,
            };
            feed.ingest(&tick, std::time::Instant::now());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let (cancel, cancel_rx) = watch::channel(false);
    let base = start_relay(&[]);
    let (a, _) = node(bus(base, "a-swarm", 1), 1, dir.path(), &clock, &cancel_rx).await;
    let (b, _) = node(bus(base, "b-swarm", 2), 2, dir.path(), &clock, &cancel_rx).await;

    // The sim minute starts once each side has heard the other: how long that
    // takes is the test machine's speed, not the sim clock's.
    let wall_deadline = std::time::Instant::now() + Duration::from_secs(60);
    let heard = |table: &Mutex<NeighborTable>, peer: u8| table.lock().get(peer).is_some();
    while !(heard(&a, 2) && heard(&b, 1)) {
        assert!(
            std::time::Instant::now() < wall_deadline,
            "the nodes never heard each other"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let t0 = clock.now();
    let mut check = clock.clock().interval(Duration::from_millis(250));
    loop {
        check.tick().await;
        let now = clock.now();
        let sim = now.saturating_duration_since(t0);
        if sim >= SIM_RUN {
            break;
        }
        assert!(
            std::time::Instant::now() < wall_deadline,
            "the sim clock stalled"
        );
        for (table, peer) in [(&a, 2u8), (&b, 1u8)] {
            let t = table.lock();
            let n = t.get(peer);
            assert!(n.is_some(), "slot {peer} dropped at sim {sim:?}");
            assert!(
                !n.unwrap().is_stale(now),
                "slot {peer} stale at sim {sim:?}"
            );
        }
    }
    for (table, peer) in [(&a, 2u8), (&b, 1u8)] {
        let c = table.lock().counters();
        assert!(
            c.beacons_rx >= 90,
            "{} beacons from slot {peer} in a sim minute: the beacon timer is not on sim time",
            c.beacons_rx
        );
        assert_eq!(c.beacons_stale_dropped, 0);
    }
    let _ = cancel.send(true);
    driver.abort();
}
