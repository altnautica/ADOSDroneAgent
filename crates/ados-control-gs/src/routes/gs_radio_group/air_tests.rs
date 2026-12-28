//! The two halves of a move against each other over a simulated air: this
//! module's steps and the receive plane's real board on the station, the real
//! channel mover on the drone. Every step of a move meets every loss and restart
//! of either side, on a paused clock, and whatever happened, the drone ends where
//! the registry has it and both hear each other.

mod sim;

use std::time::Duration;

use tokio::time::sleep;

use super::*;
use sim::{group_of, lock, Ask, Fault, Sim, G1, G2, SLOT};

/// Move the drone to `g2` and strike `after` it was asked for, or the moment the
/// drone settles there.
async fn run(ask: Ask, fault: Fault, after: Option<Duration>) -> Result<u8, String> {
    let sim = Sim::new("g1", G1, G2);
    // The drone has been heard, so nobody looks for it.
    sleep(Duration::from_secs(12)).await;
    let station = sim.station(ask);
    let the_move =
        tokio::spawn(async move { carry_out(&station, SLOT, "g2", AskedBy::Balancer).await });
    match after {
        Some(after) => sleep(after).await,
        None => sim.drone_settles_on(G2).await,
    }
    sim.strike(fault, &the_move).await;
    // Sooner than a lost drone starts to look for its station: this is what the
    // station and the move do by themselves.
    sleep(Duration::from_secs(85)).await;
    let ended = sim.settled_on().await;
    if fault == Fault::None {
        let moved = the_move.await.unwrap().moved;
        assert_eq!(moved, ended == Ok(G2), "{ask:?}: the answer is true");
    }
    ended
}

/// The table in the module's documentation, struck at every point in time a move
/// has something in flight.
#[tokio::test(start_paused = true)]
async fn whatever_is_lost_at_whatever_step_both_sides_end_in_the_same_place() {
    let mut ended = std::collections::BTreeMap::<u8, u32>::new();
    for ask in [Ask::Answered, Ask::RequestLost, Ask::AnswerLost] {
        for fault in [
            Fault::ControlRestarts,
            Fault::PlaneRestarts,
            Fault::StationPowerCut,
            Fault::DroneRadioRestarts,
            Fault::DronePowerCut,
            Fault::AirLost,
        ] {
            let at = |step: u64| Duration::from_millis(100 + step * 1_300);
            for after in (0..9).map(at).map(Some).chain([None]) {
                match run(ask, fault, after).await {
                    Ok(on) => *ended.entry(on).or_default() += 1,
                    Err(why) => panic!("{ask:?}, {fault:?} after {after:?}: {why}"),
                }
            }
        }
    }
    // Both ways a move can end were taken.
    assert!(ended[&G1] > 10 && ended[&G2] > 10, "{ended:?}");
}

#[tokio::test(start_paused = true)]
async fn an_undisturbed_move_and_one_whose_answer_is_lost_arrive() {
    assert_eq!(run(Ask::Answered, Fault::None, None).await, Ok(G2));
    assert_eq!(run(Ask::AnswerLost, Fault::None, None).await, Ok(G2));
    assert_eq!(run(Ask::RequestLost, Fault::None, None).await, Ok(G1));
}

/// A move fails, and the operator asks again while the drone is still at it.
#[tokio::test(start_paused = true)]
async fn a_move_asked_for_again_at_once_leaves_nobody_behind() {
    for wait_ms in (0..12_000).step_by(1_500) {
        let sim = Sim::new("g1", G1, G2);
        sleep(Duration::from_secs(12)).await;
        lock(&sim.w).deaf_on = Some(G2);
        let first = sim.station(Ask::Answered);
        let first =
            tokio::spawn(async move { carry_out(&first, SLOT, "g2", AskedBy::Operator).await });
        sleep(Duration::from_millis(wait_ms)).await;
        // The first caller's service restarted, so the board is asked anew.
        first.abort();
        lock(&sim.w).deaf_on = None;
        let again = carry_out(&sim.station(Ask::Answered), SLOT, "g2", AskedBy::Operator).await;
        sleep(Duration::from_secs(200)).await;
        let ended = sim.settled_on().await;
        assert!(ended.is_ok(), "after {wait_ms} ms: {ended:?}");
        if again.moved {
            assert_eq!(ended, Ok(G2), "after {wait_ms} ms");
        }
    }
}

/// The group's channel was changed under a drone that only has the radio.
#[tokio::test(start_paused = true)]
async fn a_drone_on_a_channel_the_station_left_comes_back_on_its_pairing_channel() {
    let sim = Sim::new("g2", G2, 157);
    sleep(Duration::from_secs(240)).await;
    assert_eq!(sim.settled_on().await, Ok(G1));
    assert_eq!(group_of(&sim.registry).as_deref(), Some("g1"));
}

/// The registry was written on neither side of a power cut: the drone is found
/// on a group it was never registered on, by its first beacon.
#[tokio::test(start_paused = true)]
async fn a_drone_registered_on_one_group_and_sitting_on_another_is_found() {
    for (registered, on) in [("g1", G2), ("g2", G1)] {
        let sim = Sim::new(registered, on, G2);
        sleep(Duration::from_secs(20)).await;
        assert_eq!(sim.settled_on().await, Ok(on));
    }
}
