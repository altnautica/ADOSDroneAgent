use std::time::Duration;

use super::*;
use crate::app::{App, Tab};
use crate::ui::tests::draw;
use crate::ui::vehicle::tests::{land, live_app};

/// Slot 2's table beside slots 3 (heard) and 5 (registered, silent), the stop
/// held by this node and by slot 3 as given.
fn table(own: Option<u64>, slot3: Option<u64>, own_airborne: bool) -> Value {
    json!({
        "fleet_id": 1,
        "slot": 2,
        "swarm_stop": {"latched": own.is_some(), "epoch": own.unwrap_or(0)},
        "own": {"airborne": own_airborne},
        "slots": [{"slot": 3, "device_id": "ados-c"}, {"slot": 5, "device_id": "ados-e"}],
        "neighbors": [{
            "slot": 3, "age_ms": 100, "airborne": false, "ghost": false,
            "stop_latched": slot3.is_some(), "stop_epoch": slot3.unwrap_or(0),
        }],
    })
}

fn heard(app: &mut App, body: Value) {
    app.core.now = Instant::now();
    land(app, ResourceId::SwarmNeighbors, body);
}

fn in_swarm() -> App {
    let mut app = live_app();
    heard(&mut app, table(None, None, true));
    app
}

fn press(app: &mut App, cmd: Command) -> bool {
    app.tabs.vehicle.on_command(&mut app.core, cmd)
}

fn answer(app: &mut App, tag: &'static str, press: u64, result: Result<Value, RestError>) {
    let reply = Reply {
        route: ROUTE,
        purpose: Purpose::Page {
            tag,
            data: json!(press),
        },
        result,
    };
    app.tabs.vehicle.on_reply(&mut app.core, reply);
}

fn issued() -> Result<Value, RestError> {
    Ok(json!({"ok": true, "epoch": 40, "on_air": true}))
}

fn paused() -> Result<Value, RestError> {
    Ok(json!({"status": "ok", "via": "pilot", "action": "pause"}))
}

/// Each slot's verdict word, from the drawn screen.
fn verdict_row(text: &str, slot: u64) -> String {
    let name = format!("Slot {slot} ");
    let row = text.lines().find(|l| l.contains(&name));
    let row = row.unwrap_or_else(|| panic!("no {name:?}\n{text}"));
    row[row.find(&name).unwrap() + name.len()..]
        .trim()
        .to_string()
}

#[test]
fn the_key_shows_only_in_a_swarm() {
    let mut app = live_app();
    assert!(!press(&mut app, Command::SwarmStop));
    assert!(!draw(&mut app, 160, 70).contains("Stop swarm"));
    heard(
        &mut app,
        json!({"fleet_id": 1, "slot": 2, "slots": [], "neighbors": []}),
    );
    assert!(!app.ctx_stack().contains(&Ctx::Page(PageKeys::Swarm)));

    let mut app = in_swarm();
    assert!(app.ctx_stack().contains(&Ctx::Page(PageKeys::Swarm)));
    assert!(draw(&mut app, 160, 70).contains("S Stop swarm"));
    // Nothing is stopped yet, so there is nothing to resume.
    assert!(!press(&mut app, Command::SwarmResume));
    assert!(app.core.overlays.is_empty());
}

#[test]
fn a_stop_is_confirmed_slot_by_slot_on_proof() {
    let mut app = in_swarm();
    assert!(press(&mut app, Command::SwarmStop));
    let text = draw(&mut app, 160, 70);
    assert!(verdict_row(&text, 2).starts_with("Checking"), "{text}");

    answer(&mut app, STOP_TAG, 1, issued());
    answer(&mut app, PAUSE_TAG, 1, paused());
    heard(&mut app, table(Some(40), Some(40), true));
    let text = draw(&mut app, 160, 70);
    let own = verdict_row(&text, 2);
    assert!(own.starts_with("Confirmed · this drone"), "{text}");
    assert!(verdict_row(&text, 3).starts_with("Confirmed"), "{text}");
    assert!(verdict_row(&text, 5).starts_with("Checking"), "{text}");
    assert!(text.contains("2 of 3 slots confirmed stopped"), "{text}");

    app.core.now += Duration::from_millis(5_100);
    land(
        &mut app,
        ResourceId::SwarmNeighbors,
        table(Some(40), Some(40), true),
    );
    let text = draw(&mut app, 160, 70);
    assert!(text.contains("Not confirmed: 5"), "{text}");
    assert!(verdict_row(&text, 5).starts_with("Not confirmed"), "{text}");
    assert!(text.contains("nothing heard from it"), "{text}");
}

/// The operator needs the verdicts most when this node goes quiet: a page
/// with no fresh data hides the flight readings, never who has not stopped.
#[test]
fn a_stop_keeps_its_verdicts_while_the_page_is_stale() {
    let mut app = in_swarm();
    press(&mut app, Command::SwarmStop);
    answer(&mut app, STOP_TAG, 1, issued());
    answer(&mut app, PAUSE_TAG, 1, paused());
    heard(&mut app, table(Some(40), Some(40), true));

    app.core.now += Duration::from_secs(60);
    let text = draw(&mut app, 160, 70);
    assert!(text.contains("flight readings hidden"), "{text}");
    assert!(!text.contains("LOITER"), "{text}");
    // This drone answered the stop and the Pause itself. Slot 3's last word
    // is a minute old, so it proves nothing any more.
    assert!(text.contains("Not confirmed: 3, 5"), "{text}");
}

/// The flight controller's or the pilot's refusal of the Pause is shown, and an
/// answer to an earlier press changes nothing.
#[test]
fn a_refused_pause_reads_on_this_drones_line() {
    let mut app = in_swarm();
    press(&mut app, Command::SwarmStop);
    press(&mut app, Command::SwarmStop);
    answer(&mut app, STOP_TAG, 2, issued());
    let refused =
        json!({"status": "error", "via": "pilot", "message": "pilot refused pause: no_fc"});
    answer(&mut app, PAUSE_TAG, 2, Ok(refused));
    answer(&mut app, PAUSE_TAG, 1, paused());
    let text = draw(&mut app, 160, 70);
    assert!(verdict_row(&text, 2).starts_with("Not confirmed"), "{text}");
    assert!(
        text.contains("Pause refused: No flight controller"),
        "{text}"
    );
}

#[test]
fn a_stop_that_reached_no_bus_says_so() {
    let mut app = in_swarm();
    press(&mut app, Command::SwarmStop);
    let refused = RestError::Status {
        code: 503,
        body: Some(
            json!({"error": "swarm_bus_unavailable", "message": "The swarm bus is not running."}),
        ),
    };
    answer(&mut app, STOP_TAG, 1, Err(refused));
    let text = draw(&mut app, 160, 70);
    assert!(text.contains("Not sent on the swarm radio"), "{text}");
    let toast = app
        .core
        .toasts
        .history()
        .next_back()
        .map(|t| t.text.clone());
    assert_eq!(
        toast.as_deref(),
        Some("Stop swarm: The swarm bus is not running.")
    );
}

#[test]
fn resume_asks_first_and_clears_the_results_once_taken() {
    let mut app = in_swarm();
    heard(&mut app, table(Some(40), Some(40), false));
    // A stop from elsewhere, held by this node, is judged and can be resumed.
    let text = draw(&mut app, 160, 70);
    assert!(verdict_row(&text, 2).starts_with("Confirmed"), "{text}");
    press(&mut app, Command::SwarmStop);
    assert!(press(&mut app, Command::SwarmResume));
    let Some(Overlay::Confirm(c)) = app.core.overlays.pop() else {
        panic!("resume asks");
    };
    assert_eq!(c.title, "Resume the swarm?");
    app.deliver(c.ret, OverlayResult::Cancelled);
    assert!(app.tabs.vehicle.swarm.run.is_some(), "still stopped");

    heard(&mut app, table(None, None, false));
    answer(&mut app, RESUME_TAG, 1, issued());
    assert!(app.tabs.vehicle.swarm.run.is_none());
    assert!(!app.ctx_stack().contains(&Ctx::Page(PageKeys::SwarmStopped)));
    answer(&mut app, HAND_BACK_TAG, 1, paused());
    let toast = app
        .core
        .toasts
        .history()
        .next_back()
        .map(|t| t.text.clone());
    assert_eq!(
        toast.as_deref(),
        Some("Swarm resumed. This drone is handed back.")
    );
}

/// The flight controller path answers with an ack instead of a pilot status.
#[test]
fn a_flight_command_is_taken_by_the_pilot_or_an_accepted_ack() {
    let ack = |accepted: bool| {
        Ok(
            json!({"status": "ok", "via": "fc", "ack": {"accepted": accepted, "result_name": "DENIED"}}),
        )
    };
    assert_eq!(refusal(&paused()), None);
    assert_eq!(refusal(&ack(true)), None);
    assert_eq!(refusal(&ack(false)).as_deref(), Some("DENIED"));
    assert!(refusal(&Ok(json!({"status": "ok"}))).is_some(), "no proof");
}

/// A stop pressed while the resume was on its way is not undone by its answer.
#[test]
fn a_stop_pressed_after_a_resume_stands() {
    let mut app = in_swarm();
    press(&mut app, Command::SwarmStop);
    press(&mut app, Command::SwarmStop);
    answer(&mut app, RESUME_TAG, 1, issued());
    assert!(app.tabs.vehicle.swarm.run.is_some());
}
