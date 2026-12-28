use super::*;
use std::time::Duration;

// ----- the threshold + cooldown state machine -----

fn healer() -> WifiSelfHeal {
    // The emitter points at an absent socket; emits are wait-free no-ops in
    // tests (the state machine under test never inspects shipped events).
    let events = EventEmitter::with_socket("ados-test", "/nonexistent/ados/logd.sock");
    WifiSelfHeal::new(events)
}

const COOLDOWN: Duration = Duration::from_secs(60);

/// One tick of an aircraft that may lose its link or not.
async fn step_in(
    h: &mut WifiSelfHeal,
    reachable: bool,
    now: Instant,
    may_run: bool,
) -> HealDecision {
    let may_run = std::future::ready(may_run);
    h.step("home", reachable, 2, COOLDOWN, now, may_run).await
}

/// One tick of a node that may repair.
async fn step(h: &mut WifiSelfHeal, name: &str, reachable: bool, now: Instant) -> HealDecision {
    let may_run = std::future::ready(true);
    h.step(name, reachable, 2, COOLDOWN, now, may_run).await
}

fn wait(consecutive_failures: u32) -> HealDecision {
    HealDecision::Wait {
        consecutive_failures,
    }
}

fn heal(consecutive_failures: u32) -> HealDecision {
    HealDecision::Heal {
        consecutive_failures,
    }
}

#[tokio::test]
async fn single_failure_does_not_heal() {
    let mut h = healer();
    assert_eq!(step(&mut h, "home", false, Instant::now()).await, wait(1));
}

#[tokio::test]
async fn threshold_reached_heals() {
    let mut h = healer();
    let now = Instant::now();
    assert_eq!(step(&mut h, "home", false, now).await, wait(1));
    assert_eq!(step(&mut h, "home", false, now).await, heal(2));
}

#[tokio::test]
async fn healthy_tick_clears_the_count() {
    let mut h = healer();
    let now = Instant::now();
    step(&mut h, "home", false, now).await;
    assert_eq!(step(&mut h, "home", true, now).await, HealDecision::Healthy);
    // A fresh failure starts counting from 1 again.
    assert_eq!(step(&mut h, "home", false, now).await, wait(1));
}

#[tokio::test]
async fn cooldown_blocks_a_second_heal_then_lifts() {
    let mut h = healer();
    let t0 = Instant::now();
    // Cross the threshold and heal at t0. The heal resets the running count.
    step(&mut h, "home", false, t0).await;
    assert_eq!(step(&mut h, "home", false, t0).await, heal(2));
    // Still failing inside the cooldown window: the threshold is re-met on the
    // second failure, but the recent heal owns the cooldown, so it must NOT
    // re-heal. The running count keeps climbing (it is not reset until a heal
    // actually fires) so the moment the cooldown lifts a heal can take.
    let t_in = t0 + Duration::from_secs(10);
    assert_eq!(step(&mut h, "home", false, t_in).await, wait(1));
    assert_eq!(step(&mut h, "home", false, t_in).await, wait(2));
    // After the cooldown lifts, the next sustained failure heals again. The
    // count carried into this window is 2, so this failing tick (count → 3)
    // crosses the threshold with the cooldown now expired.
    let t_after = t0 + Duration::from_secs(61);
    assert_eq!(step(&mut h, "home", false, t_after).await, heal(3));
}

#[tokio::test]
async fn an_armed_aircraft_keeps_its_link_until_it_disarms() {
    let mut h = healer();
    let t0 = Instant::now();
    assert_eq!(step_in(&mut h, false, t0, false).await, wait(1));
    let mut now = t0;
    while now < t0 + Duration::from_secs(60) {
        now += Duration::from_secs(5);
        assert_eq!(
            step_in(&mut h, false, now, false).await,
            HealDecision::WaitDisarmed
        );
    }
    // Neither a cooldown nor a new failure streak stands in the way.
    assert_eq!(step_in(&mut h, false, now, true).await, heal(14));
}

#[tokio::test]
async fn a_gateway_back_in_flight_leaves_nothing_to_repair() {
    let mut h = healer();
    let now = Instant::now();
    for _ in 0..3 {
        step_in(&mut h, false, now, false).await;
    }
    step_in(&mut h, true, now, false).await;
    assert_eq!(step_in(&mut h, false, now, true).await, wait(1));
}

#[tokio::test]
async fn per_connection_state_is_independent() {
    let mut h = healer();
    let now = Instant::now();
    // home fails twice → heals; office stays healthy.
    step(&mut h, "home", false, now).await;
    assert_eq!(step(&mut h, "home", false, now).await, heal(2));
    assert_eq!(
        step(&mut h, "office", true, now).await,
        HealDecision::Healthy
    );
    // office's first failure is still just a Wait at 1.
    assert_eq!(step(&mut h, "office", false, now).await, wait(1));
}

#[tokio::test]
async fn prune_drops_stale_connection_state() {
    let mut h = healer();
    let now = Instant::now();
    step(&mut h, "home", false, now).await;
    step(&mut h, "office", false, now).await;
    assert_eq!(h.states.len(), 2);
    // Only `home` is still a candidate; `office` state must be pruned.
    h.prune(&[WifiConnection {
        name: "home".to_string(),
        iface: "wlan0".to_string(),
    }]);
    assert_eq!(h.states.len(), 1);
    assert!(h.states.contains_key("home"));
}
