//! Taking a system id with a fake autopilot behind the MAVLink socket.

use std::sync::{Arc, Mutex};

use ados_protocol::frame::{decode_len, HEADER_SIZE, MAVLINK_MAX_FRAME};
use ados_protocol::mavlink::ardupilotmega::{
    MavCmd, MavMessage, MavResult, COMMAND_ACK_DATA, COMMAND_LONG_DATA, PARAM_SET_DATA,
};
use ados_protocol::mavlink::{parse_any, serialize_v2, MavHeader};
use ados_protocol::mavlink_socket::encode_record;
use ados_protocol::param_codec;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;

use super::*;

const ARDUPILOT: i64 = 3;
const PX4: i64 = 12;

/// The autopilot, and the vehicle state the router would publish of it.
struct Autopilot {
    /// The id it runs on, and the one it stores for its next start.
    runs: u8,
    stores: u8,
    restarts: u32,
    writes: u32,
    /// Its start sets the id back, as a start script may.
    resets: bool,
    refuses: bool,
    state: Value,
}

struct Bench {
    dir: tempfile::TempDir,
    state: AppState,
    fc: Arc<Mutex<Autopilot>>,
    reconciler: Reconciler,
    start: Instant,
    second: u64,
}

impl Bench {
    /// A drone that joined a fleet on `slot`, its autopilot on the factory id,
    /// disarmed on the ground with nobody near it.
    fn joined(slot: u8, autopilot: i64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let param = match autopilot {
            PX4 => "MAV_SYS_ID",
            _ => "MAV_SYSID",
        };
        let state = state_on_slot(dir.path(), slot, true);
        let fc = Arc::new(Mutex::new(Autopilot {
            runs: 1,
            stores: 1,
            restarts: 0,
            writes: 0,
            resets: false,
            refuses: false,
            state: json!({
                "armed": false, "autopilot": autopilot, "fc_client_use": null,
                "fc_component_id": 1, "fc_connected": true, "landed_state": "on_ground",
                "param_priming": false, "service_uptime": 600.0,
            }),
        }));
        store(dir.path(), param, 1);
        let socket = UnixListener::bind(dir.path().join("mavlink.sock")).unwrap();
        tokio::spawn(serve(socket, dir.path().into(), param, fc.clone()));
        let at = |name: &str| dir.path().join(name);
        let fleet = json!({
            "gs_device_id": "ground-0001", "gs_addr": "192.168.4.1", "gs_key": "k",
            "ssid": "fleet", "slot": slot, "token_digest": "d",
        });
        std::fs::write(at("fleet-membership.json"), fleet.to_string()).unwrap();
        Self {
            reconciler: Reconciler {
                sidecar: at("fc-identity.json"),
                membership: at("fleet-membership.json"),
                restarter: Restarter::new(at("restart.json")),
                pending: false,
            },
            dir,
            state,
            fc,
            start: Instant::now(),
            second: 0,
        }
    }

    /// The control service, or the whole computer, starts again.
    fn service_restarts(&mut self) {
        self.reconciler.restarter = Restarter::new(self.dir.path().join("restart.json"));
    }

    fn set(&self, key: &str, value: Value) {
        self.fc.lock().unwrap().state[key] = value;
    }

    fn did(&self) -> (u32, u32) {
        let fc = self.fc.lock().unwrap();
        (fc.writes, fc.restarts)
    }

    /// `seconds` later, one tick; its outcome.
    async fn tick(&mut self, seconds: u64) -> String {
        self.second += seconds;
        let snapshot = {
            let fc = self.fc.lock().unwrap();
            let mut snapshot = fc.state.clone();
            snapshot["fc_system_id"] = fc.runs.into();
            snapshot
        };
        self.state.state.set_snapshot_for_test(snapshot);
        let now = self.start + Duration::from_secs(self.second);
        let body = self.reconciler.tick(&self.state, now).await;
        body["outcome"].as_str().unwrap().to_owned()
    }

    fn note(&self) -> String {
        let body = read_sidecar(&self.dir.path().join("fc-identity.json"));
        body["note"].as_str().unwrap_or_default().to_owned()
    }
}

/// The router's parameter cache with `param` at `value`.
fn store(dir: &std::path::Path, param: &str, value: u8) {
    let cache = json!({ param: { "value": value, "param_type": 6 } }).to_string();
    std::fs::write(dir.join("params.json"), cache).unwrap();
}

async fn serve(socket: UnixListener, dir: PathBuf, param: &'static str, fc: Arc<Mutex<Autopilot>>) {
    while let Ok((mut stream, _)) = socket.accept().await {
        let mut head = [0u8; HEADER_SIZE];
        while stream.read_exact(&mut head).await.is_ok() {
            let mut frame = vec![0; decode_len(head, MAVLINK_MAX_FRAME, false).unwrap()];
            stream.read_exact(&mut frame).await.unwrap();
            let answer = take(&parse_any(&frame).unwrap().1, &dir, param, &fc);
            if let Some(answer) = answer {
                let _ = stream.write_all(&answer).await;
            }
        }
    }
}

fn take(
    message: &MavMessage,
    dir: &std::path::Path,
    param: &str,
    fc: &Mutex<Autopilot>,
) -> Option<Vec<u8>> {
    let mut fc = fc.lock().unwrap();
    match message {
        MavMessage::PARAM_SET(PARAM_SET_DATA {
            param_value,
            target_system,
            ..
        }) => {
            assert_eq!(*target_system, fc.runs);
            let bytewise = param_codec::uses_bytewise(fc.state["autopilot"].as_i64().unwrap());
            fc.stores = param_codec::decode(*param_value, 6, bytewise) as u8;
            fc.writes += 1;
            store(dir, param, fc.stores);
            None
        }
        MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            command,
            param1,
            target_system,
            ..
        }) => {
            assert_eq!(*command, MavCmd::MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN);
            assert_eq!((*param1, *target_system), (1.0, fc.runs));
            assert_eq!(fc.state["armed"], false);
            let result = match fc.refuses {
                true => MavResult::MAV_RESULT_DENIED,
                false => MavResult::MAV_RESULT_ACCEPTED,
            };
            let ack = COMMAND_ACK_DATA {
                command: *command,
                result,
            };
            let from = MavHeader {
                system_id: fc.runs,
                component_id: 1,
                sequence: 0,
            };
            fc.restarts += 1;
            if !fc.refuses {
                fc.runs = if fc.resets { 1 } else { fc.stores };
            }
            let frame = serialize_v2(from, &MavMessage::COMMAND_ACK(ack)).unwrap();
            Some(encode_record(0, &frame).unwrap())
        }
        other => panic!("not for an autopilot taking an id: {other:?}"),
    }
}

#[tokio::test]
async fn the_autopilot_is_restarted_once_and_comes_back_on_its_slot() {
    for autopilot in [ARDUPILOT, PX4] {
        let mut b = Bench::joined(7, autopilot);
        assert_eq!(b.tick(0).await, "restarting");
        assert_eq!(b.note(), "Taking slot number 7: restarting the autopilot.");
        assert_eq!(b.tick(5).await, "in_sync");
        assert_eq!(b.note(), "");
        for _ in 0..5 {
            assert_eq!(b.tick(60).await, "in_sync");
        }
        assert_eq!(b.did(), (1, 1));
        // Another slot would be another id, with a restart of its own.
        assert!(!b.dir.path().join("restart.json").exists());
    }
}

#[tokio::test]
async fn twenty_four_drones_take_their_numbers_with_nobody_near_them() {
    let mut ids = std::collections::BTreeSet::new();
    for slot in 1..=24 {
        let mut b = Bench::joined(slot, ARDUPILOT);
        b.tick(0).await;
        assert_eq!(b.tick(5).await, "in_sync", "slot {slot}");
        let expected = if slot == 1 { (0, 0) } else { (1, 1) };
        assert_eq!(b.did(), expected, "slot {slot}");
        ids.insert(b.fc.lock().unwrap().runs);
    }
    assert_eq!(ids, (1..=24).collect());
}

#[tokio::test]
async fn an_id_that_does_not_hold_ends_after_one_restart() {
    let mut b = Bench::joined(7, ARDUPILOT);
    b.fc.lock().unwrap().resets = true;
    assert_eq!(b.tick(0).await, "restarting");
    // It is back, and its start set the id back.
    store(b.dir.path(), "MAV_SYSID", 1);
    assert_eq!(b.tick(5).await, "restarting", "it may still be starting");
    assert_eq!(b.tick(60).await, "restart_failed");
    assert!(b.note().contains("not be restarted again"), "{}", b.note());
    // Neither time, nor a restart of the service or the computer begins again.
    for _ in 0..10 {
        b.service_restarts();
        assert_eq!(b.tick(60).await, "restart_failed");
    }
    assert_eq!(b.did(), (1, 1));
}

#[tokio::test]
async fn a_refused_restart_is_said_and_not_repeated() {
    let mut b = Bench::joined(7, ARDUPILOT);
    b.fc.lock().unwrap().refuses = true;
    assert_eq!(b.tick(0).await, "restart_failed");
    assert_eq!(b.tick(60).await, "restart_failed");
    assert_eq!(b.did(), (1, 1));
}

#[tokio::test]
async fn the_link_down_while_it_restarts_is_part_of_the_restart() {
    let mut b = Bench::joined(7, ARDUPILOT);
    assert_eq!(b.tick(0).await, "restarting");
    b.fc.lock().unwrap().runs = 1;
    b.set("fc_connected", false.into());
    b.set("armed", Value::Null);
    assert_eq!(b.tick(5).await, "restarting");
    b.set("fc_connected", true.into());
    b.set("armed", false.into());
    b.fc.lock().unwrap().runs = 7;
    assert_eq!(b.tick(5).await, "in_sync");
    assert_eq!(b.did(), (1, 1));
}

#[tokio::test]
async fn every_condition_holds_the_restart_back_until_it_is_over() {
    let used = |kind: &str, age_ms: u64| json!({"kind": kind, "age_ms": age_ms});
    let waits: [(&str, Value, Value, &str); 10] = [
        (
            "landed_state",
            json!("in_air"),
            json!("on_ground"),
            "on the ground",
        ),
        (
            "landed_state",
            json!("landing"),
            json!("on_ground"),
            "on the ground",
        ),
        ("fc_connected", json!(false), json!(true), "link is steady"),
        ("param_priming", json!(true), json!(false), "transfer"),
        ("service_uptime", json!(29.0), json!(30.0), "link is steady"),
        (
            "fc_client_use",
            used("sticks", 29_999),
            used("sticks", 30_000),
            "nobody has flown",
        ),
        (
            "fc_client_use",
            used("change", 0),
            used("change", 30_000),
            "nobody has flown",
        ),
        (
            "fc_client_use",
            used("transfer", 100),
            used("transfer", 31_000),
            "transfer",
        ),
        (
            "fc_client_use",
            used("calibration", 0),
            used("calibration", 30_000),
            "calibration",
        ),
        // A router that does not say.
        ("fc_client_use", json!({}), Value::Null, "nobody has flown"),
    ];
    for (key, held, free, why) in waits {
        let mut b = Bench::joined(7, ARDUPILOT);
        // The id is stored; only the restart is left.
        store(b.dir.path(), "MAV_SYSID", 7);
        b.fc.lock().unwrap().stores = 7;
        b.set(key, held.clone());
        for _ in 0..3 {
            assert_eq!(b.tick(60).await, "restart_waiting", "{key} {held}");
        }
        assert!(b.note().contains(why), "{key} {held}: {}", b.note());
        assert_eq!(b.did(), (0, 0));
        b.set(key, free);
        assert_eq!(b.tick(5).await, "restarting", "{key} {held}");
        assert_eq!(b.did(), (0, 1));
    }
}

#[tokio::test]
async fn an_armed_drone_waits_and_so_does_one_that_does_not_say_it_landed() {
    let mut b = Bench::joined(7, ARDUPILOT);
    b.set("armed", true.into());
    b.set("landed_state", Value::Null);
    for _ in 0..3 {
        assert_eq!(b.tick(60).await, "deferred_armed");
    }
    assert!(b.note().contains("disarmed"), "{}", b.note());
    assert_eq!(b.did(), (0, 0));
    // Thirty seconds disarmed stand in for the word of the autopilot, counted
    // afresh after every arming.
    b.set("armed", false.into());
    assert_eq!(b.tick(5).await, "restart_waiting");
    assert_eq!(b.tick(29).await, "restart_waiting");
    b.set("armed", true.into());
    b.tick(1).await;
    b.set("armed", false.into());
    assert_eq!(b.tick(5).await, "restart_waiting");
    assert_eq!(b.tick(29).await, "restart_waiting");
    assert_eq!(b.did(), (1, 0));
    assert_eq!(b.tick(1).await, "restarting");
}

#[tokio::test]
async fn an_operator_at_the_pilot_holds_the_restart_back() {
    let on_the_ground = json!({
        "fc_client_use": null, "fc_connected": true, "landed_state": "on_ground",
        "param_priming": false, "service_uptime": 600.0,
    });
    let long = Some(restart::QUIET_FOR);
    let ask = |in_use| restart::waits_for(Some(&on_the_ground), long, in_use);
    assert_eq!(ask(true), Some(Wait::InUse));
    assert_eq!(ask(false), None);
}

#[tokio::test]
async fn adoption_off_or_a_slot_given_by_hand_restarts_nothing() {
    let mut b = Bench::joined(7, ARDUPILOT);
    let off = "video:\n  wfb:\n    fleet_slot: 7\nmavlink:\n  adopt_slot_system_id: false\n";
    std::fs::write(b.dir.path().join("config.yaml"), off).unwrap();
    assert_eq!(b.tick(60).await, "disabled");
    assert_eq!((b.did(), b.note().as_str()), ((0, 0), ""));

    let mut b = Bench::joined(7, ARDUPILOT);
    std::fs::remove_file(b.dir.path().join("fleet-membership.json")).unwrap();
    assert_eq!(b.tick(60).await, "written");
    assert_eq!(b.tick(60).await, "written");
    assert_eq!(b.did(), (1, 0));
}
