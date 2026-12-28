//! One operator's frames while the drone changes link.

use std::collections::HashMap;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use super::hotspot::{open, station, Drone, Stream};
use super::*;

/// Keep drone `slot` heard on the radio, as its once-a-second heartbeat does.
fn beacon(b: &Bench, slot: u8) -> tokio::task::JoinHandle<()> {
    let peers = b.peers.clone();
    peers.observe_system_id(slot, 1);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            peers.observe_system_id(slot, 1);
        }
    })
}

/// The drone's end of the leg while Wi-Fi is there: its state ten times a
/// second, an answer to every ping, and what it was sent so far.
async fn talk(ws: &mut Stream, lasting: Duration, got: &mut Vec<Value>) -> Instant {
    let end = Instant::now() + lasting;
    let mut state = tokio::time::interval(Duration::from_millis(100));
    let mut last = Instant::now();
    while Instant::now() < end {
        tokio::select! {
            _ = state.tick() => {
                let frame = json!({"kind": "pilot", "ts_ms": 1, "data": {"owner": "pilot"}});
                ws.send(Message::text(frame.to_string())).await.unwrap();
                last = Instant::now();
            }
            msg = ws.next() => read(msg.unwrap().unwrap(), got),
        }
    }
    last
}

fn read(msg: Message, got: &mut Vec<Value>) {
    if let Message::Text(t) = msg {
        got.push(serde_json::from_str(&t).unwrap());
    }
}

/// Everything that went up the radio, in order, with when it did. The drone does
/// every action.
fn radio_log(b: &Bench) -> Arc<Mutex<Vec<(Instant, Value)>>> {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (radio, seen, relay) = (b.radio.clone(), log.clone(), b.relay.clone());
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok(n) = radio.recv(&mut buf).await {
            let (_, inner) = aux_mux::decode(&buf[..n]).unwrap();
            let (to, _, body) = aux_mux::from_drone_payload(inner).unwrap();
            assert_eq!(to.slot, 1);
            let body = serde_json::to_value(pilot::peek_op(body).unwrap().1).unwrap();
            if body["op"] == "action" {
                let done = json!({"actions": [{"id": body["id"], "ok": true}]});
                let state = pilot::encode_op("state", &done).unwrap();
                relay.deliver(1, &[&[1], &state[..]].concat());
            }
            seen.lock().unwrap().push((Instant::now(), body));
        }
    });
    log
}

fn seqs(frames: impl IntoIterator<Item = Value>) -> Vec<u64> {
    frames
        .into_iter()
        .filter(|f| f["op"] == "input")
        .map(|f| {
            assert_eq!((&f["sid"], &f["session"]), (&json!("t1"), &json!(3)));
            f["seq"].as_u64().unwrap()
        })
        .collect()
}

#[tokio::test]
async fn the_sticks_move_within_half_a_second_and_no_old_one_arrives() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let on_air = beacon(&b, 1);
    let log = radio_log(&b);
    let (mut c, mut ws) = open(&b, &drone).await;
    // Sticks at 50 Hz for the whole flight.
    let sticks = tokio::spawn(async move {
        let mut given = Vec::new();
        for seq in 0..100 {
            c.send(input(seq, Some(1))).await;
            given.push(Instant::now());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        given
    });
    let mut got = Vec::new();
    let last_word = talk(&mut ws, Duration::from_millis(600), &mut got).await;
    let given = sticks.await.unwrap();
    // What the socket still held when Wi-Fi went.
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(QUIET, ws.next()).await {
        read(msg, &mut got);
    }

    let by_wifi = seqs(got);
    let log = std::mem::take(&mut *log.lock().unwrap());
    let (first_at, _) = log[0];
    let took = first_at - last_word;
    let in_time = Duration::from_millis(480)..Duration::from_millis(800);
    assert!(in_time.contains(&took), "{took:?}");
    let by_radio = seqs(log.iter().map(|(_, f)| f.clone()));
    for ((at, _), seq) in log.iter().zip(&by_radio) {
        let age = *at - given[*seq as usize].min(*at);
        assert!(
            age < Duration::from_millis(100),
            "stick {seq} is {age:?} old"
        );
    }
    // One link each, and never an older one after a newer one.
    let all: Vec<u64> = by_wifi.iter().chain(&by_radio).copied().collect();
    assert!(all.is_sorted_by(|a, b| a < b), "{all:?}");
    assert_eq!(all.last(), Some(&99));
    on_air.abort();
}

#[tokio::test]
async fn every_action_in_a_loss_is_answered_once_and_goes_out_once() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let on_air = beacon(&b, 1);
    let log = radio_log(&b);
    let (mut c, mut ws) = open(&b, &drone).await;
    // One action every 25 ms through the silence and past the move. The drone
    // hears them all and answers none: Wi-Fi is gone in the other direction.
    let mut got = Vec::new();
    talk(&mut ws, Duration::from_millis(200), &mut got).await;
    for n in 0..40 {
        c.send(action("pause", &format!("a{n}"), Some(1))).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut answers: HashMap<String, bool> = HashMap::new();
    while answers.len() < 40 {
        let r = c.next().await;
        if r["op"] == "action_result" {
            let id = r["id"].as_str().unwrap().to_owned();
            assert!(r["ok"] == true || r["err"] == "delivery_unknown", "{r}");
            assert!(answers.insert(id, r["ok"] == true).is_none(), "{r}");
        }
    }
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(QUIET, ws.next()).await {
        read(msg, &mut got);
    }
    let ids = |frames: &[Value]| -> Vec<String> {
        let actions = frames.iter().filter(|f| f["op"] == "action");
        actions.map(|f| f["id"].as_str().unwrap().into()).collect()
    };
    let radio: Vec<Value> = log.lock().unwrap().iter().map(|(_, f)| f.clone()).collect();
    let (by_wifi, by_radio) = (ids(&got), ids(&radio));
    assert!(!by_wifi.is_empty() && !by_radio.is_empty());
    for n in 0..40 {
        let id = format!("a{n}");
        let count = |ids: &[String]| ids.iter().filter(|i| **i == id).count();
        let sent = (count(&by_wifi), count(&by_radio));
        // Nobody knows about one written to the lost link, whether or not it
        // arrived; else the drone got it over the radio and said so.
        match answers[&id] {
            true => assert_eq!(sent, (0, 1), "{id}"),
            false => assert!(sent.0 <= 1 && sent.1 == 0, "{id}: {sent:?}"),
        }
    }
    on_air.abort();
}

#[tokio::test]
async fn a_heartbeat_and_a_goodbye_go_over_both_links_and_sticks_over_one() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let on_air = beacon(&b, 1);
    let log = radio_log(&b);
    let (mut c, mut ws) = open(&b, &drone).await;
    for op in ["hb", "release", "bye"] {
        let frame =
            json!({"op": op, "src": "mc", "sid": "t1", "session": 3, "target_device": device(1)});
        c.send(frame).await;
    }
    c.send(input(1, Some(1))).await;
    let mut got = Vec::new();
    talk(&mut ws, Duration::from_millis(200), &mut got).await;
    let ops = |frames: &[Value]| -> Vec<String> {
        let ops = frames.iter().map(|f| f["op"].as_str().unwrap().into());
        ops.collect()
    };
    let radio: Vec<Value> = log.lock().unwrap().iter().map(|(_, f)| f.clone()).collect();
    assert_eq!(ops(&got), ["hb", "release", "bye", "input"]);
    assert_eq!(ops(&radio), ["hb", "bye"]);
    assert_eq!(radio[0]["sid"], "t1", "the same surface on both");
    on_air.abort();
}

#[tokio::test]
async fn with_both_links_lost_no_stick_is_sent_or_kept() {
    let drone = Drone::new().await;
    let b = station(&drone, 0).await;
    let (mut c, ws) = open(&b, &drone).await;
    drop(ws);
    // The leg notices the closed socket.
    tokio::time::sleep(QUIET).await;
    let before = b.unsent();
    for seq in 1..=10 {
        c.send(input(seq, Some(1))).await;
    }
    assert_eq!(c.act(Some(1)).await["err"], "delivery_unknown");
    assert_eq!(b.unsent(), before + 10);
    // The radio hears it again: only what is sent from now on goes there.
    let log = radio_log(&b);
    let on_air = beacon(&b, 1);
    c.send(input(11, Some(1))).await;
    tokio::time::sleep(QUIET).await;
    let sent: Vec<Value> = log.lock().unwrap().iter().map(|(_, f)| f.clone()).collect();
    assert_eq!(seqs(sent), [11]);
    on_air.abort();
}
