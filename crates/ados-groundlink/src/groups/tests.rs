use super::*;
use ados_protocol::radio_groups::Addressee;
use futures_util::FutureExt;

struct Bench {
    board: Arc<GroupBoard>,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

/// A station with drones 1 to 3, the third on `g2`.
fn bench(groups: &[(&str, u8)]) -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fleet.json");
    let mut registry = FleetRegistry::default();
    for n in 1..=3 {
        registry.allocate(&format!("drone-000{n}")).unwrap();
    }
    registry.set_group("drone-0003", "g2");
    registry.persist(&path).unwrap();
    let board = Arc::new(GroupBoard::new(5602, path.clone()));
    let running: Vec<(String, u8)> = groups.iter().map(|(g, c)| ((*g).to_owned(), *c)).collect();
    board.set_running(&running);
    board.refresh_registry();
    Bench {
        board,
        path,
        _dir: dir,
    }
}

/// Both groups run, `g1` on the newer session.
fn both_up(b: &Bench) {
    for (id, epoch, slots) in [("g1", 101, [1, 2].as_slice()), ("g2", 100, &[3])] {
        let lane = b.board.lane(id);
        lane.set_state(GroupState::Up, None);
        lane.set_transmitting(Some(epoch));
        lane.set_listening(slots.iter().copied().collect());
    }
}

fn state(b: &Bench) -> MoveState {
    b.board.doc().moves[0].state
}

#[test]
fn one_group_serves_every_drone_on_the_station_s_own_channel_and_ports() {
    let b = bench(&[("g1", 153)]);
    let lane = b.board.lane("g1");
    assert_eq!(lane.slots(), [1, 2, 3], "whatever group a drone is on");
    let base = WfbConfig {
        channel: 157,
        ..WfbConfig::default()
    };
    let config = lane.config(&base);
    assert_eq!(config.rendezvous_channel(), 157);
    assert_eq!(config.aux_tx_port, base.aux_tx_port);
    assert_eq!(lane.control_port(), TX_CONTROL_PORT);
    assert!(b.board.doc().hopping);
    assert_eq!(&*b.board.ports().aux(Addressee::Slot(3)), [5602]);
}

#[test]
fn each_of_several_groups_serves_its_own_drones_on_its_own_channel_and_ports() {
    let b = bench(&[("g1", 149), ("g2", 153)]);
    let (g1, g2) = (b.board.lane("g1"), b.board.lane("g2"));
    assert_eq!(g1.slots(), [1, 2]);
    assert_eq!(g2.slots(), [3]);
    let config = g2.config(&WfbConfig::default());
    assert_eq!(config.rendezvous_channel(), 153);
    assert_eq!(config.aux_tx_port, g2.aux_port());
    let ports = b.board.ports();
    assert_eq!(&*ports.aux(Addressee::Slot(3)), [g2.aux_port()]);
    assert_eq!(&*ports.control(Addressee::Slot(1)), [TX_CONTROL_PORT]);
    assert_eq!(&*ports.aux(Addressee::Fleet), [5602, g2.aux_port()]);
    assert!(!b.board.doc().hopping);
}

/// A drone whose group does not run is served by the first group, which also
/// always hears the slot a newly paired drone transmits on.
#[test]
fn the_first_group_takes_the_drones_nobody_else_serves() {
    let b = bench(&[("g1", 149), ("g3", 161)]);
    assert_eq!(b.board.lane("g1").slots(), [1, 2, 3]);
    assert!(b.board.lane("g3").slots().is_empty());

    let mut registry = FleetRegistry::load(&b.path);
    registry.set_group("drone-0001", "g3");
    registry.persist(&b.path).unwrap();
    assert_eq!(b.board.lane("g1").slots(), [2, 3, 1]);
    assert_eq!(b.board.lane("g3").slots(), [1]);
}

#[test]
fn a_drone_moves_once_it_is_heard_on_the_new_channel_after_it_settled() {
    let b = bench(&[("g1", 149), ("g2", 153)]);
    both_up(&b);
    let now = Instant::now();
    b.board.begin_move(2, "g2").unwrap();
    let g2 = b.board.lane("g2");
    assert_eq!(g2.slots(), [3, 2], "both groups listen for it");
    assert_eq!(b.board.lane("g1").slots(), [1, 2]);
    assert!(b.board.arrivals().is_empty(), "it was not told yet");

    b.board.step_moves(|_| None, now);
    assert_eq!(state(&b), MoveState::Preparing);
    g2.set_listening(BTreeSet::from([2, 3]));
    g2.set_transmitting(Some(102));
    b.board.step_moves(|_| None, now);
    assert_eq!(state(&b), MoveState::Ready);
    assert!(b.board.told_move(2, 5_000));
    assert_eq!(b.board.arrivals(), [(g2.control_port(), 153)]);
    let both = [5602, g2.aux_port()];
    assert_eq!(&*b.board.ports().aux(Addressee::Slot(2)), both);

    let heard = |device: &str| {
        Some(Heard {
            channel: if device == "drone-0001" { 149 } else { 153 },
            at_unix: 6.0,
        })
    };
    assert!(b.board.step_moves(heard, now));
    assert_eq!(state(&b), MoveState::Arrived);

    // The control surface writes the registry, and that ends it.
    let mut registry = FleetRegistry::load(&b.path);
    registry.set_group("drone-0002", "g2");
    registry.persist(&b.path).unwrap();
    b.board.refresh_registry();
    assert!(b.board.doc().moves.is_empty());
    assert_eq!(b.board.lane("g1").slots(), [1]);
    assert_eq!(&*b.board.ports().aux(Addressee::Slot(2)), [g2.aux_port()]);
}

#[tokio::test]
async fn a_group_on_an_older_session_is_asked_for_a_newer_one() {
    let b = bench(&[("g1", 149), ("g2", 153)]);
    both_up(&b);
    let g2 = b.board.lane("g2");
    assert!(g2.until_raised().now_or_never().is_none());
    b.board.begin_move(2, "g2").unwrap();
    b.board.step_moves(|_| None, Instant::now());
    assert!(g2.until_raised().now_or_never().is_some());
    let g1 = b.board.lane("g1");
    assert!(g1.until_raised().now_or_never().is_none());
    g2.set_transmitting(Some(102));
    assert!(g2.until_raised().now_or_never().is_none());
}

#[test]
fn a_move_that_cannot_be_is_refused_in_words() {
    let b = bench(&[("g1", 149), ("g2", 153), ("g3", 161)]);
    let why = |slot, to: &str| b.board.begin_move(slot, to).unwrap_err().0;
    assert!(why(2, "g9").contains("no radio group called g9"));
    assert!(why(3, "g2").contains("already on"));
    assert!(why(9, "g2").contains("not registered"));
    b.board
        .lane("g3")
        .set_state(GroupState::Down, Some("No adapter is plugged in.".into()));
    assert!(why(2, "g3").contains("not running"));
    b.board.begin_move(2, "g2").unwrap();
    assert!(why(2, "g2").contains("already moving"));

    let one = bench(&[("g1", 149)]);
    let refused = one.board.begin_move(2, "g2").unwrap_err();
    assert!(refused.0.contains("one radio channel"));
}

#[test]
fn a_restarted_service_goes_on_listening_for_a_drone_it_sent_off() {
    let b = bench(&[("g1", 149), ("g2", 153)]);
    let mut before = RadioGroupsDoc::default();
    let sent = |slot, settles_at_ms| GroupMove {
        slot,
        device_id: format!("drone-000{slot}"),
        from: "g1".into(),
        to: "g2".into(),
        settles_at_ms,
        ..Default::default()
    };
    // One was told to go, one was not, and one is registered there already.
    before.moves = vec![sent(1, Some(1)), sent(2, None), sent(3, Some(1))];
    b.board.resume_moves(&before);
    let open: Vec<u8> = b.board.doc().moves.iter().map(|m| m.slot).collect();
    assert_eq!(open, [1]);
    assert_eq!(b.board.lane("g2").slots(), [3, 1]);
}

#[test]
fn a_group_that_is_down_never_speaks_over_one_that_runs() {
    let b = bench(&[("g1", 149), ("g2", 153)]);
    let (g1, g2) = (b.board.lane("g1"), b.board.lane("g2"));
    g1.set_state(GroupState::Down, None);
    assert!(g1.speaks_when_down() && !g2.speaks_when_down());
    g2.set_state(GroupState::Up, None);
    assert!(!g1.speaks_when_down());
    assert!(bench(&[("g1", 149)]).board.lane("g1").speaks_when_down());
}

/// Drones 1 and 2 beacon on `g1`, and drone 3 as `third` says.
fn with_third(third: Heard) -> impl Fn(&str) -> Option<Heard> {
    move |device| {
        Some(match device {
            "drone-0003" => third,
            _ => Heard {
                channel: 149,
                at_unix: third.at_unix,
            },
        })
    }
}

/// A drone that was paired again, or whose move this station lost power in, is
/// on the channel of another group than the registry has it on.
#[test]
fn a_drone_that_went_quiet_is_found_wherever_it_is() {
    let b = bench(&[("g1", 149), ("g2", 153), ("g3", 161)]);
    let slots = |group: &str| b.board.lane(group).slots();
    let start = Instant::now();
    let step = |channel, at: u64, now: u64| {
        // The others beacon all the time.
        let third = Heard {
            channel,
            at_unix: at as f64,
        };
        let others = with_third(Heard {
            at_unix: now as f64,
            ..third
        });
        let heard = |device: &str| match device {
            "drone-0003" => Some(third),
            other => others(other),
        };
        let now = start + std::time::Duration::from_secs(now);
        b.board.step_moves(heard, now)
    };
    step(153, 1, 1);
    step(153, 50, 50);
    step(153, 50, 109);
    assert_eq!((slots("g1"), slots("g3")), (vec![1, 2], vec![]));
    step(153, 50, 110);
    assert_eq!(slots("g2"), [3], "it may still be there");
    assert_eq!((slots("g1"), slots("g3")), (vec![1, 2, 3], vec![3]));
    let sought = |group| b.board.sought_on(group);
    assert_eq!(sought("g3"), BTreeSet::from([3]));
    assert!(sought("g2").is_empty(), "its own group receives all of it");
    assert!(b.board.doc().moves.is_empty());

    step(161, 120, 120);
    let found = &b.board.doc().moves[0];
    assert_eq!((found.slot, found.state), (3, MoveState::Arrived));
    assert_eq!(found.to, "g3");
    let mut registry = FleetRegistry::load(&b.path);
    registry.set_group("drone-0003", "g3");
    registry.persist(&b.path).unwrap();
    b.board.refresh_registry();
    step(161, 120, 121);
    assert_eq!((slots("g1"), slots("g2")), (vec![1, 2], vec![]));
    assert_eq!(slots("g3"), [3]);
    assert!(b.board.doc().moves.is_empty());
}

/// After a power cut nothing says where the drones are.
#[test]
fn a_station_that_just_started_listens_for_every_drone_on_every_group() {
    let b = bench(&[("g1", 149), ("g2", 153)]);
    let now = Instant::now();
    b.board.step_moves(|_| None, now);
    assert_eq!(b.board.lane("g1").slots(), [1, 2, 3]);
    assert_eq!(b.board.lane("g2").slots(), [3, 1, 2]);
    let third = |at_unix| Heard {
        channel: 153,
        at_unix,
    };
    b.board.step_moves(with_third(third(1.0)), now);
    assert_eq!(b.board.lane("g1").slots(), [1, 2]);
    assert_eq!(b.board.lane("g2").slots(), [3]);
}
