//! Several drones on one system id, with no sockets: the test plays the drones.

use bytes::Bytes;
use futures_util::FutureExt;

use super::*;

struct Field {
    lan: FleetLan,
    ground: Arc<Ground>,
}

impl Field {
    fn new() -> Self {
        let ground = ground();
        let lan = FleetLan::new(ground.dedupe.clone());
        Self { lan, ground }
    }

    /// The drone on `slot` joins the hotspot.
    fn joins(&self, slot: u8) -> DroneAddress {
        let endpoint = Endpoint {
            mavlink: SocketAddr::from(([127, 0, 0, 1], 9)),
            api_key: "k".into(),
        };
        let link = Arc::new(Link::new(slot, endpoint));
        link.set_connected_for_test(true);
        let task = tokio::spawn(std::future::pending());
        add(&self.lan, slot, Some(Attached { link, task }))
    }

    /// The autopilot of the drone on `slot` says it is `id`, over the hotspot.
    fn says(&self, slot: u8, id: u8, sequence: u8) {
        let heartbeat = Bytes::from(vehicle_heartbeat(id, sequence));
        link(&self.lan, slot).message_for_test(&self.ground, &heartbeat);
    }

    /// The same over the radio.
    fn radios(&self, slot: u8, id: u8) {
        let now = Instant::now().into_std();
        let heartbeat = vehicle_heartbeat(id, 0);
        locked(&self.ground.dedupe).is_duplicate(slot, Bearer::Radio, &heartbeat, now);
    }

    /// What waits for the drone on `slot`.
    fn waiting(&self, slot: u8) -> Vec<u8> {
        let waiting = link(&self.lan, slot).queue.next().now_or_never();
        waiting.unwrap_or_default()
    }
}

#[tokio::test]
async fn twenty_four_drones_on_one_id_are_flown_at_once_by_their_own_clients() {
    let f = Field::new();
    let mut published = f.ground.fc.subscribe();
    let fleet: Vec<DroneAddress> = (1..=24).map(|slot| f.joins(slot)).collect();
    for round in 0..3u8 {
        for drone in &fleet {
            f.says(drone.slot, 1, round);
        }
        // Identical bytes from every one of them, and each is its own.
        for drone in &fleet {
            let got = published.try_recv().unwrap();
            assert_eq!(got.slot, Some(drone.slot));
        }
        for drone in &fleet {
            assert!(f.lan.route(Some(*drone), arm(1)).is_empty());
            for other in &fleet {
                let want = if other == drone { arm(1) } else { Vec::new() };
                assert_eq!(f.waiting(other.slot), want);
            }
        }
        // The control service restarts.
        f.lan.set_table(None);
        f.lan.settle();
    }
    // A program that can only name the id reaches none of them.
    assert!(f.lan.route(None, arm(1)).is_empty());
    assert!((1..=24).all(|slot| f.waiting(slot).is_empty()));
    assert_eq!(f.lan.refused(), 1);
    let snapshot = locked(&f.ground.relayed).to_wire(std::time::Instant::now());
    assert_eq!(snapshot.unwrap()["others"].as_array().unwrap().len(), 23);
}

#[tokio::test(start_paused = true)]
async fn a_client_of_one_drone_never_reaches_another_as_the_ids_change_hands() {
    let f = Field::new();
    let (one, two) = (f.joins(1), add(&f.lan, 2, None));
    f.says(1, 1, 0);
    f.radios(2, 1);
    assert_eq!(f.lan.route(Some(two), arm(1)), [(Some(two), arm(1))]);
    // Drone 1 takes another id. Its client still names the old one, and so does
    // a program: drone 2 has it now, and had to share it a moment ago.
    f.says(1, 5, 1);
    assert!(f.lan.route(Some(one), arm(1)).is_empty());
    assert!(f.lan.route(None, arm(1)).is_empty());
    assert!(f.waiting(1).is_empty());
    assert_eq!(f.lan.refused(), 2);
    assert!(f.lan.route(Some(one), arm(5)).is_empty());
    assert_eq!(f.waiting(1), arm(5));
    // A command with no target is for the named drone alone.
    assert!(f.lan.route(Some(one), arm(0)).is_empty());
    assert_eq!(f.waiting(1), arm(0));
    assert_eq!(f.lan.route(Some(two), arm(0)), [(Some(two), arm(0))]);
    // A minute on the id is drone 2's alone, for a program as well.
    tokio::time::advance(Duration::from_secs(61)).await;
    f.radios(2, 1);
    assert_eq!(f.lan.route(None, arm(1)), [(Some(two), arm(1))]);
}

#[tokio::test(start_paused = true)]
async fn after_a_restart_an_id_names_nobody_until_the_fleet_was_heard() {
    let f = Field::new();
    let one = f.joins(1);
    let two = add(&f.lan, 2, None);
    // The router has just started and heard drone 1 only.
    f.says(1, 1, 0);
    assert!(f.lan.route(None, arm(1)).is_empty());
    assert!(f.waiting(1).is_empty());
    // Its own client flies it at once.
    f.lan.route(Some(one), arm(1));
    assert_eq!(f.waiting(1), arm(1));
    // Drone 2 is heard, on another id.
    f.radios(2, 2);
    f.lan.route(None, arm(1));
    assert_eq!(f.waiting(1), arm(1));
    assert_eq!(f.lan.route(None, arm(2)), [(Some(two), arm(2))]);
}

#[tokio::test]
async fn a_removed_drone_that_still_flies_keeps_its_id_from_naming_another() {
    let f = Field::new();
    let two = add(&f.lan, 2, None);
    f.radios(2, 1);
    // Slot 1's drone was removed and never confirmed.
    f.radios(1, 1);
    // Drone 2 is the only one registered: with its address on it, a program's
    // command cannot reach the other.
    for to in [None, Some(two)] {
        assert_eq!(f.lan.route(to, arm(1)), [(Some(two), arm(1))]);
    }
    // One more registered, and the id alone names nobody.
    add(&f.lan, 3, None);
    f.radios(3, 3);
    assert!(f.lan.route(None, arm(1)).is_empty());
}

/// A mode change as ArduPilot's users send it: a base mode of 1, which is not a
/// value of the dialect's enum.
fn guided(target_system: u8) -> Vec<u8> {
    let mut f = vec![0xFD, 6, 0, 0, 0, 255, 190, 11, 0, 0];
    // The custom mode (guided), the target, the base mode and a checksum.
    f.extend([4, 0, 0, 0, target_system, 1, 0, 0]);
    f
}

#[tokio::test]
async fn a_mode_change_the_decoder_refuses_goes_to_the_drone_it_names_or_to_none() {
    let f = Field::new();
    let (one, two) = (f.joins(1), add(&f.lan, 2, None));
    f.says(1, 1, 0);
    f.radios(2, 1);
    // Both drones are on id 1.
    assert!(f.lan.route(None, guided(1)).is_empty());
    assert!(f.waiting(1).is_empty());
    assert_eq!(f.lan.refused(), 1);
    assert_eq!(f.lan.route(Some(two), guided(1)), [(Some(two), guided(1))]);
    assert!(f.lan.route(Some(one), guided(1)).is_empty());
    assert_eq!(f.waiting(1), guided(1));
}

#[tokio::test]
async fn what_names_nobody_is_for_the_only_drone_and_refused_with_several() {
    let f = Field::new();
    let one = add(&f.lan, 1, None);
    let position = frame(255, 0, &MavMessage::ODOMETRY(Default::default()));
    for frame in [arm(0), guided(0), position.clone(), arm(1)] {
        assert_eq!(f.lan.route(None, frame.clone()), [(Some(one), frame)]);
    }
    add(&f.lan, 2, None);
    for frame in [arm(0), guided(0), position, vec![0xFD, 9, 0]] {
        assert!(f.lan.route(None, frame).is_empty());
    }
    assert_eq!(f.lan.refused(), 4);
    // What moves no aircraft is still for all of them.
    let all = f.lan.route(None, gcs_heartbeat());
    assert_eq!(all, [(None, gcs_heartbeat())]);
}

#[tokio::test(start_paused = true)]
async fn a_drone_that_went_quiet_still_gets_what_its_own_client_sends() {
    let f = Field::new();
    let (one, two) = (add(&f.lan, 1, None), add(&f.lan, 2, None));
    f.radios(1, 5);
    f.radios(2, 5);
    tokio::time::advance(Duration::from_secs(600)).await;
    assert_eq!(f.lan.route(Some(one), arm(5)), [(Some(one), arm(5))]);
    // Until its autopilot is heard on another id.
    f.radios(1, 6);
    assert!(f.lan.route(Some(one), arm(5)).is_empty());
    assert_eq!(f.lan.route(Some(two), arm(5)), [(Some(two), arm(5))]);
}

#[tokio::test]
async fn a_ground_station_s_heartbeat_never_changes_a_drone_s_id() {
    let f = Field::new();
    let one = add(&f.lan, 1, None);
    add(&f.lan, 2, None);
    f.radios(1, 5);
    let odd = HEARTBEAT_DATA {
        mavtype: MavType::MAV_TYPE_GCS,
        autopilot: MavAutopilot::MAV_AUTOPILOT_GENERIC,
        ..Default::default()
    };
    let odd = frame(255, 0, &MavMessage::HEARTBEAT(odd));
    let now = Instant::now().into_std();
    locked(&f.ground.dedupe).is_duplicate(1, Bearer::Radio, &odd, now);
    assert_eq!(f.lan.route(Some(one), arm(5)), [(Some(one), arm(5))]);
    assert!(f.lan.route(Some(one), arm(255)).is_empty());
}

#[tokio::test]
async fn another_drone_on_the_radio_with_the_same_id_moves_nobody_there() {
    let f = Field::new();
    let one = f.joins(1);
    f.says(1, 1, 0);
    add(&f.lan, 2, None);
    f.radios(2, 1);
    f.lan.settle();
    // Wi-Fi is silent past the point of moving, and the radio hears id 1.
    tokio::time::sleep(Duration::from_millis(600)).await;
    f.radios(2, 1);
    assert!(f.lan.route(Some(one), arm(1)).is_empty());
    assert_eq!(f.lan.status()["links"][0]["carrier"], "wifi");
}
