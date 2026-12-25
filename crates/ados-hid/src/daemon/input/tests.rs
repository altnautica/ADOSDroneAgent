use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ados_hmi::pic::{Clock, PicArbiter};
use serde_json::json;
use tokio::sync::Mutex;

use super::{claim_heartbeat, primary_disconnect_request, CLIENT_HINT, PIC_HEARTBEAT_EVERY};
use ados_protocol::commands::PicCommand;

use crate::input::{Gamepad, Snapshot};
use crate::pic_ipc::dispatch;

/// A clock the test sets, in seconds.
#[derive(Clone, Default)]
struct FakeClock(Arc<AtomicU64>);

impl Clock for FakeClock {
    fn monotonic(&self) -> f64 {
        self.0.load(Ordering::SeqCst) as f64
    }
    fn wall_ms(&self) -> i64 {
        0
    }
}

fn pads(ids: &[&str]) -> Snapshot {
    ids.iter()
        .map(|id| {
            let pad = Gamepad {
                device_id: (*id).to_string(),
                name: "pad".to_string(),
                path: String::new(),
                vendor: 0,
                product: 0,
            };
            ((*id).to_string(), pad)
        })
        .collect()
}

#[tokio::test]
async fn a_connected_pad_keeps_its_claim_and_a_removed_one_lets_it_expire() {
    let clock = FakeClock::default();
    let arbiter = Arc::new(Mutex::new(PicArbiter::with_clock(Box::new(clock.clone()))));
    arbiter
        .lock()
        .await
        .on_gamepad_connected("evdev-0", CLIENT_HINT);
    let mut attached = pads(&["evdev-0"]);
    let mut released_at = None;
    for s in 1..=200u64 {
        clock.0.store(s, Ordering::SeqCst);
        if s == 120 {
            attached = pads(&["evdev-1"]);
        }
        if s.is_multiple_of(PIC_HEARTBEAT_EVERY.as_secs()) {
            let state = dispatch(br#"{"op":"get_state"}"#, &arbiter).await;
            if let Some(req) = claim_heartbeat(&state, &attached) {
                let reply = dispatch(&serde_json::to_vec(&req).unwrap(), &arbiter).await;
                assert_eq!(reply["ok_heartbeat"], true);
            }
        }
        if arbiter.lock().await.watchdog_tick().is_some() {
            released_at = Some(s);
            break;
        }
    }
    // The last beat was at 110 s.
    assert_eq!(released_at, Some(141));
}

#[test]
fn another_holders_claim_is_never_heartbeated() {
    let state = json!({"primary_gamepad_id": null, "claimed_by": "op-b"});
    assert_eq!(claim_heartbeat(&state, &pads(&["evdev-0"])), None);
    let free = json!({"primary_gamepad_id": null, "claimed_by": null});
    assert_eq!(claim_heartbeat(&free, &pads(&["evdev-0"])), None);
}

#[test]
fn primary_removal_carries_the_holder() {
    let state = json!({"primary_gamepad_id": "evdev-0", "claimed_by": "hdmi-kiosk"});
    assert_eq!(
        primary_disconnect_request(&state, "evdev-0"),
        Some(PicCommand::Disconnect {
            client_id: Some("hdmi-kiosk".into())
        })
    );
}

#[test]
fn unbound_or_unclaimed_primary_sends_no_disconnect() {
    // The claim moved to an operator: the arbiter unbound the gamepad.
    let moved = json!({"primary_gamepad_id": null, "claimed_by": "op-b"});
    assert_eq!(primary_disconnect_request(&moved, "evdev-0"), None);
    let other = json!({"primary_gamepad_id": "evdev-1", "claimed_by": "hdmi-kiosk"});
    assert_eq!(primary_disconnect_request(&other, "evdev-0"), None);
    let free = json!({"primary_gamepad_id": "evdev-0", "claimed_by": null});
    assert_eq!(primary_disconnect_request(&free, "evdev-0"), None);
}
