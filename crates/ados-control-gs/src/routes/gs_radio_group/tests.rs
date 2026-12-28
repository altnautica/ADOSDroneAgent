use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use ados_groundlink::groups::{GroupBoard, Heard};
use ados_protocol::radio_groups::GroupState;

use super::*;

const G1: u8 = 149;
const G2: u8 = 153;

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap().as_millis() as u64
}

/// Where the drone goes when it is asked.
#[derive(Clone, Copy, PartialEq)]
enum Drone {
    Refuses,
    Goes,
    /// Goes, and its answer is lost.
    GoesSilently,
    GoesAndReturns,
    Vanishes,
}

/// The real board of the receive plane, with a drone that acts by script.
struct Bench {
    board: Arc<GroupBoard>,
    drone: Drone,
    asked: Mutex<Vec<Value>>,
    /// The channel the drone beacons on once it has decided.
    on: Mutex<Option<u8>>,
    registry: PathBuf,
    _dir: tempfile::TempDir,
}

impl Bench {
    fn new(drone: Drone) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let registry = dir.path().join("fleet.json");
        let mut fleet = FleetRegistry::default();
        fleet.allocate("drone-0001").unwrap();
        fleet.persist(&registry).unwrap();
        let board = Arc::new(GroupBoard::new(5602, registry.clone()));
        board.set_running(&[("g1".into(), G1), ("g2".into(), G2)]);
        board.refresh_registry();
        for id in ["g1", "g2"] {
            let lane = board.lane(id);
            lane.set_state(GroupState::Up, None);
            lane.set_transmitting(Some(7));
            lane.set_listening(BTreeSet::from([1]));
        }
        Self {
            board,
            drone,
            asked: Mutex::default(),
            on: Mutex::default(),
            registry,
            _dir: dir,
        }
    }

    fn group(&self) -> String {
        let fleet = FleetRegistry::load(&self.registry);
        let slot = fleet.slots().next().unwrap().group_id().to_owned();
        slot
    }
}

impl Station for Bench {
    async fn command(&self, cmd: GroundlinkCommand) -> Result<(), String> {
        match cmd {
            GroundlinkCommand::GroupMoveBegin { slot, to } => self
                .board
                .begin_move(slot.unwrap(), &to.unwrap())
                .map_err(|e| e.0),
            GroundlinkCommand::GroupMoveTold {
                slot,
                settles_at_ms,
            } => self
                .board
                .told_move(slot.unwrap(), settles_at_ms.unwrap())
                .then_some(())
                .ok_or_else(String::new),
            GroundlinkCommand::GroupMoveEnd { slot } => {
                self.board.end_move(slot.unwrap());
                Ok(())
            }
            other => panic!("{other:?}"),
        }
    }

    async fn groups(&self) -> Option<RadioGroupsDoc> {
        let on = *self.on.lock().unwrap();
        // Well after it decided: the wall clock does not run with the test's.
        let at_unix = now_ms() as f64 / 1000.0 + 3600.0;
        let heard = |_: &str| on.map(|channel| Heard { channel, at_unix });
        self.board.step_moves(heard, std::time::Instant::now());
        Some(self.board.doc())
    }

    async fn ask(&self, body: Value) -> Asked {
        self.asked.lock().unwrap().push(body);
        let (on, answer) = match self.drone {
            Drone::Refuses => (None, Asked::Refused("It flies in a swarm.".into())),
            Drone::Goes => (Some(G2), Asked::Going),
            Drone::GoesSilently => (Some(G2), Asked::Silent),
            Drone::GoesAndReturns => (Some(G1), Asked::Going),
            Drone::Vanishes => (None, Asked::Silent),
        };
        *self.on.lock().unwrap() = on;
        answer
    }

    async fn keep(&self, group: &str) -> bool {
        keep_group(&self.registry, "drone-0001", group)
    }

    async fn kept(&self) -> Option<String> {
        Some(self.group())
    }

    fn now_ms(&self) -> u64 {
        now_ms()
    }
}

#[tokio::test(start_paused = true)]
async fn a_drone_heard_on_the_new_channel_is_registered_there() {
    for drone in [Drone::Goes, Drone::GoesSilently] {
        let bench = Bench::new(drone);
        let result = carry_out(&bench, 1, "g2", AskedBy::Balancer).await;
        assert_eq!(result, MoveResult::moves());
        assert_eq!(bench.group(), "g2");
        assert_eq!(
            *bench.asked.lock().unwrap(),
            [json!({"group": "g2", "channel": G2, "automatic": true})]
        );
        bench.board.refresh_registry();
        assert!(bench.board.doc().moves.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_drone_that_does_not_go_stays_registered_where_it_is() {
    for (drone, why, open) in [
        (Drone::Refuses, "swarm", 0),
        (Drone::GoesAndReturns, "went back", 1),
        (Drone::Vanishes, "not heard", 1),
    ] {
        let bench = Bench::new(drone);
        let result = carry_out(&bench, 1, "g2", AskedBy::Operator).await;
        assert!(!result.moved);
        assert!(result.reason.unwrap().contains(why));
        assert_eq!(bench.group(), "g1");
        assert_eq!(bench.board.doc().moves.len(), open);
    }
}

#[tokio::test(start_paused = true)]
async fn the_drone_is_not_asked_before_the_new_group_listens() {
    let bench = Bench::new(Drone::Goes);
    bench.board.lane("g2").set_listening(BTreeSet::new());
    let result = carry_out(&bench, 1, "g2", AskedBy::Operator).await;
    assert!(result.reason.unwrap().contains("did not get ready"));
    assert!(bench.asked.lock().unwrap().is_empty());
    assert!(bench.board.doc().moves.is_empty());

    let result = carry_out(&bench, 1, "g4", AskedBy::Operator).await;
    assert!(result.reason.unwrap().contains("no radio group called g4"));
}

#[tokio::test(start_paused = true)]
async fn an_arrival_nobody_waits_for_is_registered_too() {
    let bench = Bench::new(Drone::Goes);
    bench.board.begin_move(1, "g2").unwrap();
    bench.groups().await;
    assert!(bench.board.told_move(1, now_ms()));
    keep_arrivals(&bench.registry, &bench.board.doc());
    assert_eq!(bench.group(), "g1", "it has not arrived yet");
    *bench.on.lock().unwrap() = Some(G2);
    keep_arrivals(&bench.registry, &bench.groups().await.unwrap());
    assert_eq!(bench.group(), "g2");
}

#[test]
fn only_a_word_of_the_drone_that_it_stays_is_a_refusal() {
    let answered = |status, error: &str| {
        let body = json!({"error": error, "detail": "why"});
        Asked::from(Ok(Answer { status, body }))
    };
    assert_eq!(answered(200, ""), Asked::Going);
    let refused = Asked::Refused("why".into());
    assert_eq!(answered(409, "E_SWARM"), refused);
    assert_eq!(answered(503, "E_RADIO_DOWN"), refused);
    // Its radio, or something on the way to it, did not answer in time.
    for (status, error) in [(504, "E_RADIO_SILENT"), (502, ""), (503, ""), (500, "")] {
        assert_eq!(answered(status, error), Asked::Silent, "{status}");
    }
    assert_eq!(Asked::from(Err("timeout".into())), Asked::Silent);
}
