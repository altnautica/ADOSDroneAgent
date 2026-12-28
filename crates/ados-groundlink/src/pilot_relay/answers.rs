//! The drone's answers to actions that went to it over the radio.
//!
//! The radio's downlink carries no `action_result`. The drone's state does say
//! what became of the last actions, by the id each was sent with, and it comes
//! twice a second. So an action over the radio is answered from there, and only
//! then is it reported as done. When nothing comes in time the answer says that
//! nobody knows: the uplink may well reach a drone whose downlink does not.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ados_protocol::pilot::{self, ActionEcho};
use tokio::time::Instant;

use super::leg::Asked;

/// How long after the operator's press the drone's answer is waited for. A
/// surface gives up half a second later, with less to say.
pub(super) const RADIO_ANSWER_WAIT: Duration = Duration::from_millis(2500);
/// The least time a drone is given, for an action that waited for the hotspot leg
/// before it went to the radio.
const LEAST_WAIT: Duration = Duration::from_millis(500);

struct Waiting {
    slot: u8,
    asked: Asked,
    /// When the answer is that nobody knows; `None` once the drone has said that
    /// it has the action and is at it.
    until: Option<Instant>,
}

/// The actions the drones on the radio have not answered.
#[derive(Default)]
pub(super) struct Answers {
    waiting: Mutex<Vec<Waiting>>,
}

impl Answers {
    fn waiting(&self) -> MutexGuard<'_, Vec<Waiting>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for the answer of the drone on `slot` to `asked`, which the operator
    /// gave at `at`. An action without an id cannot be answered.
    pub(super) fn wait(&self, slot: u8, asked: Asked, at: Instant) {
        if asked.id.is_none() {
            return asked.answer(Err(pilot::DELIVERY_UNKNOWN.to_owned()));
        }
        let until = (at + RADIO_ANSWER_WAIT).max(Instant::now() + LEAST_WAIT);
        self.waiting().push(Waiting {
            slot,
            asked,
            until: Some(until),
        });
    }

    /// Take a state the drone on `slot` sent down.
    pub(super) fn hear(&self, slot: u8, state: &impl serde::Serialize) {
        let mut waiting = self.waiting();
        if !waiting.iter().any(|w| w.slot == slot) {
            return;
        }
        let Ok(mut state) = serde_json::to_value(state) else {
            return;
        };
        let echoes: Vec<ActionEcho> =
            serde_json::from_value(state["actions"].take()).unwrap_or_default();
        for echo in echoes {
            let mine = |w: &mut Waiting| w.slot == slot && w.asked.id.as_deref() == Some(&*echo.id);
            match echo.ok {
                None => {
                    for w in waiting.iter_mut().filter_map(|w| mine(w).then_some(w)) {
                        w.until = None;
                    }
                }
                Some(ok) => {
                    for w in waiting.extract_if(.., mine) {
                        let refusal = || echo.err.clone().unwrap_or_else(|| "refused".to_owned());
                        w.asked.answer(if ok { Ok(()) } else { Err(refusal()) });
                    }
                }
            }
        }
    }

    /// Answer what has waited long enough.
    pub(super) fn expire(&self) {
        let now = Instant::now();
        let late =
            |w: &mut Waiting| w.asked.abandoned() || w.until.is_some_and(|until| until <= now);
        for w in self.waiting().extract_if(.., late) {
            w.asked.answer(Err(pilot::DELIVERY_UNKNOWN.to_owned()));
        }
    }
}
