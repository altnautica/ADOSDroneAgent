//! A drone that is on another Wi-Fi moves to the network of its join file.

use super::*;

const WAITING: &str = "Waiting for the network ADOS-GS-FIELD.";

/// A drone without an address toward the ground station, with a join file. The
/// clock moves only as the test says.
async fn elsewhere() -> (Bench, Joiner<FakeHost>) {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.machine().addr = None;
    let joiner = b.joiner();
    tokio::time::pause();
    (b, joiner)
}

/// Step at the pace of the running node for `seconds`, and answer what the
/// operator was told last.
async fn steps(joiner: &mut Joiner<FakeHost>, seconds: u64) -> String {
    let mut told = String::new();
    for _ in 0..seconds / RETRY.as_secs() {
        let status = joiner.step().await;
        told = status.and_then(|s| s.reason).unwrap_or_default();
        tokio::time::advance(RETRY).await;
        settle().await;
    }
    told
}

/// Let a look that waits for nothing finish.
async fn settle() {
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
}

/// How many scans and moves the drone made.
fn tries(b: &Bench) -> (usize, usize) {
    let machine = b.machine();
    (machine.scans, machine.activations)
}

/// An address where nobody listens.
async fn silent() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

#[tokio::test]
async fn it_moves_after_half_a_minute_to_a_network_in_range() {
    let (b, mut joiner) = elsewhere().await;
    b.machine().takes = true;
    assert_eq!(steps(&mut joiner, 30).await, WAITING);
    assert_eq!(tries(&b), (0, 0));
    steps(&mut joiner, 3).await;
    assert_eq!(tries(&b), (1, 1));
    steps(&mut joiner, 90).await;
    assert_eq!(tries(&b), (1, 1), "it is on the network");
}

#[tokio::test]
async fn a_network_that_turns_it_down_is_tried_ever_less_often_and_named() {
    let (b, mut joiner) = elsewhere().await;
    steps(&mut joiner, 33).await;
    let mut activations = 1;
    assert_eq!(tries(&b).1, activations);
    // The last wait is the longest there is. One step has gone by since the try.
    for wait in [120, 240, 480, 600, 600] {
        tokio::time::advance(Duration::from_secs(wait - 6)).await;
        let told = steps(&mut joiner, 3).await;
        assert_eq!(
            told,
            format!("{WAITING} The network did not take this drone. Check its Wi-Fi password in the ground station's settings and copy a new join file.")
        );
        assert_eq!(tries(&b).1, activations, "before {wait} s");
        steps(&mut joiner, 3).await;
        activations += 1;
        assert_eq!(tries(&b).1, activations, "after {wait} s");
    }
}

#[tokio::test]
async fn it_moves_once_it_may_lose_its_link() {
    let (b, mut joiner) = elsewhere().await;
    b.machine().may_move = false;
    let told = steps(&mut joiner, 90).await;
    assert_eq!(
        told,
        format!("{WAITING} The drone moves to it once it is disarmed.")
    );
    assert_eq!(tries(&b), (0, 0));
    b.machine().may_move = true;
    steps(&mut joiner, 3).await;
    assert_eq!(tries(&b), (1, 1));
}

#[tokio::test]
async fn it_keeps_its_wifi_while_the_network_is_out_of_range() {
    let (b, mut joiner) = elsewhere().await;
    b.machine().in_range = false;
    let told = steps(&mut joiner, 180).await;
    assert_eq!(told, format!("{WAITING} It is not in range."));
    assert_eq!(tries(&b), (3, 0));
    b.machine().in_range = true;
    steps(&mut joiner, 60).await;
    assert_eq!(tries(&b), (4, 1));
}

#[tokio::test]
async fn another_join_file_starts_the_wait_afresh() {
    let (b, mut joiner) = elsewhere().await;
    steps(&mut joiner, 27).await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    steps(&mut joiner, 30).await;
    assert_eq!(tries(&b).1, 0);
    steps(&mut joiner, 3).await;
    assert_eq!(tries(&b).1, 1);
}

#[tokio::test]
async fn a_member_without_a_join_file_is_never_moved() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    assert_eq!(joiner.step().await.unwrap().state, JoinState::Joined);
    b.machine().addr = None;
    tokio::time::pause();
    steps(&mut joiner, 90).await;
    assert_eq!(tries(&b), (0, 0));
}

/// Over Ethernet it may reach the ground station with its Wi-Fi elsewhere.
#[tokio::test]
async fn a_refused_drone_that_reaches_the_ground_station_is_not_moved() {
    let b = bench().await;
    b.answers(expired());
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(300)).await;
    tokio::time::resume();
    let status = joiner.step().await.unwrap();
    assert_eq!(status.state, JoinState::Refused);
    // The wait counts from its last answer.
    b.machine().addr = None;
    joiner.step().await;
    settle().await;
    assert_eq!(tries(&b), (0, 0));
}

/// The operator's Wi-Fi uses the same addresses, so the drone has one there
/// that looks right.
#[tokio::test]
async fn an_address_on_another_wifi_with_the_same_range_does_not_keep_it_there() {
    for answers in [false, true] {
        let mut b = bench().await;
        b.join_file("ground-0001").store(&b.paths.pending).unwrap();
        *b.says.lock().unwrap() = Says::Plain(404, "Not here".into());
        if !answers {
            b.endpoint = silent().await;
        }
        b.machine().takes = true;
        let mut joiner = b.joiner();
        joiner.step().await;
        settle().await;
        let status = joiner.step().await.unwrap();
        assert_eq!(status.state, JoinState::Joining);
        assert_eq!(status.reason.as_deref(), Some(WAITING));
        settle().await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        // The first takes in the look before, the second makes the one due.
        for _ in 0..2 {
            joiner.step().await;
            settle().await;
        }
        assert_eq!(tries(&b), (1, 1), "answers: {answers}");
    }
}

#[tokio::test]
async fn on_the_network_a_silent_ground_station_is_not_a_reason_to_move() {
    let mut b = bench().await;
    b.endpoint = silent().await;
    b.machine().on_network = true;
    let routed = JoinFile {
        gs_addr: Ipv4Addr::new(192, 168, 50, 10),
        ..b.join_file("ground-0001")
    };
    for (file, says) in [
        (b.join_file("ground-0001"), "The ground station does not answer yet."),
        (routed, "No answer from the ground station at 192.168.50.10. If it has another address now, reserve 192.168.50.10 for it in the router, or copy a new join file to the drone."),
    ] {
        file.store(&b.paths.pending).unwrap();
        let mut joiner = b.joiner();
        for _ in 0..3 {
            let status = joiner.step().await.unwrap();
            assert_eq!(status.reason.as_deref(), Some(says));
            settle().await;
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(300)).await;
        tokio::time::resume();
        joiner.step().await;
        settle().await;
        assert_eq!(tries(&b), (0, 0));
    }
}

#[tokio::test]
async fn on_the_network_without_the_ground_stations_range_it_says_so_and_stays() {
    let (b, mut joiner) = elsewhere().await;
    b.machine().on_network = true;
    assert_eq!(
        steps(&mut joiner, 90).await,
        "On the network ADOS-GS-FIELD, but the ground station's address 192.168.4.1 is not on it. Copy a new join file to the drone."
    );
    assert_eq!(tries(&b), (0, 0));
}

/// A scan takes longer than the status stays fresh.
#[tokio::test]
async fn a_slow_try_holds_up_nothing_and_a_dropped_join_ends_it() {
    for another in [false, true] {
        let (b, mut joiner) = elsewhere().await;
        let done = Arc::new(tokio::sync::Barrier::new(2));
        b.machine().scanning = Some(Arc::clone(&done));
        steps(&mut joiner, 33).await;
        assert_eq!(steps(&mut joiner, 90).await, WAITING);
        assert_eq!(tries(&b), (1, 0), "one at a time");

        if another {
            b.join_file("ground-0001").store(&b.paths.pending).unwrap();
        } else {
            std::fs::remove_file(&b.paths.pending).unwrap();
        }
        steps(&mut joiner, 3).await;
        b.machine().scanning = None;
        done.wait().await;
        steps(&mut joiner, 24).await;
        assert_eq!(tries(&b), (1, 0), "another file: {another}");
        tokio::time::resume();
    }
}
