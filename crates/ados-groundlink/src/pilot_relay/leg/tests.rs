use serde_json::json;

use serde_json::Value;

use super::connection::to_json;
use super::*;

/// A leg that counts as open, with no task taking its queue.
fn held() -> Leg {
    let shared = Arc::new(Shared::default());
    assert!(shared.note_heard(), "its first words open it");
    let leg = Leg {
        slot: 1,
        shared,
        counters: AuxCounters::new(),
        task: tokio::spawn(async {}),
    };
    assert_eq!(settle(&leg, false, None).0, Bearer::Wifi);
    leg
}

/// The link the leg's drone is on, and the bodies it hands to the radio.
fn settle(leg: &Leg, radio: bool, table: Option<Bearer>) -> (Bearer, Vec<Vec<u8>>) {
    let mut held = Vec::new();
    let bearer = leg.settle(radio, table, &mut held);
    (bearer, held.into_iter().map(|h| h.body).collect())
}

fn frame<'a>(kind: Kind, sid: Option<&'a str>, body: &'a [u8]) -> Frame<'a> {
    Frame {
        kind,
        both: false,
        sid,
        body,
    }
}

fn send(leg: &Leg, kind: Kind, sid: Option<&str>, body: &[u8]) -> bool {
    leg.send(frame(kind, sid, body))
}

fn body(op: &str, seq: u32) -> Vec<u8> {
    pilot::encode_op(op, &json!({ "seq": seq })).unwrap()
}

fn waiting(leg: &Leg) -> Vec<(String, u64)> {
    leg.shared
        .state()
        .queue
        .iter()
        .map(|i| {
            let v: Value = serde_json::from_str(&to_json(&i.body).unwrap()).unwrap();
            (v["op"].as_str().unwrap().into(), v["seq"].as_u64().unwrap())
        })
        .collect()
}

#[tokio::test]
async fn only_the_newest_stick_frame_of_a_surface_waits() {
    let leg = held();
    let (a, b) = (Some("a"), Some("b"));
    for seq in 1..=5 {
        assert!(send(&leg, Kind::Input, a, &body("input", seq)));
    }
    send(&leg, Kind::Input, b, &body("input", 50));
    send(&leg, Kind::Other, a, &body("hb", 6));
    send(&leg, Kind::Input, a, &body("input", 7));
    assert_eq!(
        waiting(&leg),
        [("input".into(), 50), ("hb".into(), 6), ("input".into(), 7)]
    );
    // No older stick follows a release; the other surface's stays.
    send(&leg, Kind::Stop, a, &body("release", 8));
    assert_eq!(
        waiting(&leg),
        [
            ("input".into(), 50),
            ("hb".into(), 6),
            ("release".into(), 8)
        ]
    );
}

fn arm() -> pilot::ActionReq {
    pilot::ActionReq {
        name: "arm".into(),
        src: "mc".into(),
        args: None,
        id: None,
    }
}

fn ask(leg: &Leg, seq: u32) -> Option<oneshot::Receiver<ActionResult>> {
    leg.ask(&arm(), frame(Kind::Other, None, &body("action", seq)))
}

const MS: fn(u64) -> Duration = Duration::from_millis;

#[tokio::test(start_paused = true)]
async fn a_leg_that_is_not_answered_takes_nothing() {
    let leg = held();
    tokio::time::advance(MS(500)).await;
    assert!(!leg.live());
    assert!(!send(&leg, Kind::Input, None, &body("input", 1)));
    assert!(ask(&leg, 2).is_none());
    assert!(waiting(&leg).is_empty());
}

#[tokio::test]
async fn a_full_queue_refuses_rather_than_drops() {
    let leg = held();
    for seq in 0..QUEUE_MAX as u32 {
        assert!(send(&leg, Kind::Other, None, &body("hb", seq)));
    }
    assert!(!send(&leg, Kind::Other, None, &body("hb", 99)));
    // With nothing to go to, what the closed leg held is counted.
    leg.shared.close(false);
    settle(&leg, false, None);
    let unsent = leg.counters.snapshot().pilot_frames_unsent;
    assert_eq!(unsent, QUEUE_MAX as u64);
    assert!(!leg.live());
}

#[tokio::test(start_paused = true)]
async fn nothing_is_written_to_a_drone_that_does_not_answer_and_old_sticks_never() {
    let leg = held();
    let next = |leg: &Leg| leg.shared.next(&leg.counters).map(|i| i.body);
    tokio::time::advance(MS(150)).await;
    send(&leg, Kind::Input, None, &body("input", 1));
    assert_eq!(next(&leg), Some(body("input", 1)));

    tokio::time::advance(MS(60)).await;
    send(&leg, Kind::Input, None, &body("input", 2));
    send(&leg, Kind::Other, None, &body("session.take", 3));
    assert_eq!(next(&leg), None, "it is being asked");
    // It answers late, but not too late: the stick is.
    tokio::time::advance(MS(280)).await;
    assert!(leg.live());
    leg.shared.note_heard();
    send(&leg, Kind::Input, Some("b"), &body("input", 4));
    tokio::time::advance(MS(25)).await;
    assert_eq!(next(&leg), Some(body("session.take", 3)));
    assert_eq!(next(&leg), Some(body("input", 4)));
    assert_eq!(next(&leg), None);
    assert_eq!(leg.counters.snapshot().pilot_frames_unsent, 1);
}

#[tokio::test(start_paused = true)]
async fn at_a_loss_the_waiting_frames_go_to_the_radio_once_and_in_order() {
    let leg = held();
    tokio::time::advance(MS(250)).await;
    send(&leg, Kind::Input, None, &body("input", 1));
    send(&leg, Kind::Stop, None, &body("release", 2));
    let answer = ask(&leg, 3).unwrap();
    let hb = body("hb", 4);
    leg.send(Frame {
        both: true,
        ..frame(Kind::Other, None, &hb)
    });
    tokio::time::advance(MS(249)).await;
    assert_eq!(settle(&leg, true, None).0, Bearer::Wifi);
    tokio::time::advance(MS(1)).await;
    let mut held = Vec::new();
    assert_eq!(leg.settle(true, None, &mut held), Bearer::Rtl);
    let bodies: Vec<&[u8]> = held.iter().map(|h| h.body.as_slice()).collect();
    assert_eq!(bodies, [body("release", 2), body("action", 3)]);
    // Whoever sends it on answers it.
    for asked in held.into_iter().filter_map(|h| h.asked) {
        asked.answer(Ok(()));
    }
    assert!(answer.await.unwrap().ok);
    assert_eq!(settle(&leg, true, None), (Bearer::Rtl, vec![]));
}

#[tokio::test(start_paused = true)]
async fn the_way_back_needs_the_table_ten_clean_seconds_and_twenty_since_the_move() {
    let leg = held();
    tokio::time::advance(MS(500)).await;
    assert_eq!(settle(&leg, true, Some(Bearer::Wifi)).0, Bearer::Rtl);
    leg.shared.close(false);
    // The drone talks again from now on, ten times a second.
    let talk = async |seconds: u64, table| {
        for tenth in 1..=seconds * 10 {
            leg.shared.note_heard();
            if settle(&leg, true, table).0 == Bearer::Wifi {
                return Some(tenth);
            }
            tokio::time::advance(MS(100)).await;
        }
        None
    };
    assert_eq!(talk(15, Some(Bearer::Wifi)).await, None);
    // The control service restarts: nobody decides.
    assert_eq!(talk(15, None).await, None);
    assert_eq!(talk(15, Some(Bearer::Rtl)).await, None);
    assert_eq!(talk(1, Some(Bearer::Wifi)).await, Some(1));
    // The radio goes while the leg is there: that needs no table.
    assert_eq!(talk(1, Some(Bearer::Rtl)).await, None);
    assert_eq!(settle(&leg, false, None).0, Bearer::Wifi);
}

#[tokio::test(start_paused = true)]
async fn a_leg_that_was_never_open_leaves_the_radio_at_once_when_it_is() {
    let leg = held();
    leg.shared.close(true);
    assert_eq!(settle(&leg, true, Some(Bearer::Wifi)).0, Bearer::Rtl);
    assert_eq!(settle(&leg, false, Some(Bearer::Wifi)).0, Bearer::None);
    leg.shared.note_heard();
    assert_eq!(settle(&leg, true, Some(Bearer::Wifi)).0, Bearer::Wifi);
    // Unless the table keeps the drone on the radio.
    leg.shared.close(true);
    leg.shared.note_heard();
    assert_eq!(settle(&leg, true, Some(Bearer::Rtl)).0, Bearer::Rtl);
}
