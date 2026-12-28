//! Delivery of the pad's actions over a lossy radio: each press goes up under
//! its own id, again every [`REPEAT_MS`], until the drone's pilot state echoes
//! the id. The pilot acts on an id once however often it hears it. A press is
//! for the drone selected when it was made, and ends with that selection.

use serde_json::Value;

use super::wire;

/// An action the drone has not echoed is sent again this often.
pub const REPEAT_MS: u64 = 100;
/// An action the drone never echoed is given up after this long.
pub const GIVE_UP_MS: u64 = 2000;
/// How long an echoed action waits for the flight controller's verdict.
const VERDICT_MS: u64 = 5000;

#[derive(Debug, Clone)]
struct Press {
    name: String,
    id: String,
    pressed_ms: u64,
    sent_ms: u64,
    echoed: bool,
}

/// An action that did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    pub name: String,
    /// The pilot's refusal; `None` when the drone never answered.
    pub err: Option<String>,
}

/// One tick's work.
#[derive(Debug, Default, PartialEq)]
pub struct Tick {
    /// The repeats to send now.
    pub send: Vec<Value>,
    pub failed: Vec<Failed>,
}

/// The presses still on their way.
#[derive(Debug, Default)]
pub struct ActionRepeater {
    /// The device id of the drone the presses are for.
    target: Option<String>,
    presses: Vec<Press>,
}

/// Whether pressing `new` ends the repeats of `old`: the operator's newer
/// motion or arming command replaces the older one, so a late repeat never
/// undoes it. A stop is only ended by a new take-off or arm, and a control
/// mode by another control mode.
fn replaces(new: &str, old: &str) -> bool {
    let mode = |n: &str| n.starts_with("control_mode:");
    match old {
        _ if old == new => true,
        "kill" => matches!(new, "arm" | "takeoff" | "launch"),
        _ => mode(old) == mode(new),
    }
}

impl ActionRepeater {
    /// Act on `target`. A press the earlier drone has not answered is not
    /// repeated: its answer comes in a state this pad no longer follows.
    pub fn aim(&mut self, target: Option<&str>) {
        if self.target.as_deref() != target {
            self.target = target.map(str::to_owned);
            self.presses.clear();
        }
    }

    /// The operator asked for `binding_action`: the frame to send now, `None`
    /// with no drone to act on.
    pub fn press(&mut self, binding_action: &str, now_ms: u64) -> Option<Value> {
        let target = self.target.as_deref()?;
        let id = format!("{:08x}", wire::new_session());
        let name = wire::pilot_action(binding_action);
        self.presses.retain(|p| !replaces(name, &p.name));
        let msg = wire::action(name, &id, target);
        self.presses.push(Press {
            name: name.to_owned(),
            id,
            pressed_ms: now_ms,
            sent_ms: now_ms,
            echoed: false,
        });
        Some(msg)
    }

    /// Advance to `now_ms` with the drone's latest pilot state, if any.
    pub fn tick(&mut self, state: Option<&Value>, now_ms: u64) -> Tick {
        let echoes = state.and_then(|s| s["actions"].as_array());
        let mut out = Tick::default();
        let Some(target) = self.target.as_deref() else {
            return out;
        };
        self.presses.retain_mut(|p| {
            let echo = echoes.and_then(|a| a.iter().find(|e| e["id"] == p.id.as_str()));
            let age = now_ms.saturating_sub(p.pressed_ms);
            if let Some(e) = echo {
                p.echoed = true;
                if e["ok"] == false {
                    out.failed.push(Failed {
                        name: p.name.clone(),
                        err: Some(e["err"].as_str().unwrap_or("refused").to_owned()),
                    });
                }
                if !e["ok"].is_null() {
                    return false;
                }
            }
            if p.echoed {
                return age < VERDICT_MS;
            }
            if age >= GIVE_UP_MS {
                out.failed.push(Failed {
                    name: p.name.clone(),
                    err: None,
                });
                return false;
            }
            if now_ms.saturating_sub(p.sent_ms) >= REPEAT_MS {
                p.sent_ms = now_ms;
                out.send.push(wire::action(&p.name, &p.id, target));
            }
            true
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn aimed() -> ActionRepeater {
        let mut r = ActionRepeater::default();
        r.aim(Some("drone-0001"));
        r
    }

    /// The times of the repeats sent in 20 ms ticks over `[from, to)`.
    fn repeats(r: &mut ActionRepeater, state: Option<&Value>, from: u64, to: u64) -> Vec<u64> {
        (from..to)
            .step_by(20)
            .flat_map(|t| r.tick(state, t).send.into_iter().map(move |_| t))
            .collect()
    }

    #[test]
    fn a_press_repeats_at_10_hz_under_one_id_until_the_drone_echoes_it() {
        let mut r = aimed();
        let first = r.press("kill", 0).unwrap();
        let old = json!({"actions": [{"id": "someone-else", "ok": true}]});
        assert_eq!(
            repeats(&mut r, Some(&old), 20, 420),
            vec![100, 200, 300, 400]
        );
        assert_eq!(r.tick(None, 500).send, vec![first.clone()]);
        // Heard, waiting on the flight controller: nothing more to send.
        let id = first["id"].clone();
        let heard = json!({"actions": [{"id": id, "ok": null}]});
        assert!(repeats(&mut r, Some(&heard), 520, 1200).is_empty());
        let done = json!({"actions": [{"id": first["id"], "ok": true}]});
        assert_eq!(r.tick(Some(&done), 1200), Tick::default());
        assert!(repeats(&mut r, None, 1220, 4000).is_empty());
    }

    #[test]
    fn an_action_never_echoed_is_given_up_after_two_seconds() {
        let mut r = aimed();
        r.press("pause", 0);
        assert_eq!(repeats(&mut r, None, 20, 2000).len(), 19);
        let t = r.tick(None, 2000);
        assert!(t.send.is_empty());
        assert_eq!(
            t.failed,
            vec![Failed {
                name: "pause".into(),
                err: None
            }]
        );
        assert_eq!(r.tick(None, 2100), Tick::default());
    }

    #[test]
    fn a_refusal_is_reported_once() {
        let mut r = aimed();
        let id = r.press("arm", 0).unwrap()["id"].clone();
        let no = json!({"actions": [{"id": id, "ok": false, "err": "not_ready:gps"}]});
        assert_eq!(
            r.tick(Some(&no), 20).failed,
            vec![Failed {
                name: "arm".into(),
                err: Some("not_ready:gps".into())
            }]
        );
        assert_eq!(r.tick(Some(&no), 40), Tick::default());
    }

    #[test]
    fn a_late_repeat_never_undoes_a_newer_press() {
        let sent = |r: &mut ActionRepeater, t: u64| -> Vec<String> {
            r.tick(None, t)
                .send
                .iter()
                .map(|m| m["name"].as_str().unwrap().to_owned())
                .collect()
        };
        let mut r = aimed();
        r.press("arm", 0);
        r.press("control_mode:elrs", 10);
        r.press("kill", 20);
        assert_eq!(sent(&mut r, 120), ["control_mode:elrs", "kill"]);
        // A stop keeps going through anything but a new arm.
        r.press("rth", 130);
        assert_eq!(sent(&mut r, 230), ["control_mode:elrs", "kill", "rth"]);
        r.press("arm", 240);
        assert_eq!(sent(&mut r, 340), ["control_mode:elrs", "arm"]);
    }

    #[test]
    fn a_press_never_follows_the_pad_to_another_drone() {
        let mut r = aimed();
        assert_eq!(r.press("arm", 0).unwrap()["target_device"], "drone-0001");
        r.aim(Some("drone-0001"));
        assert_eq!(r.tick(None, 100).send[0]["target_device"], "drone-0001");
        r.aim(Some("drone-0002"));
        assert!(repeats(&mut r, None, 120, 3000).is_empty());
        r.aim(None);
        assert_eq!(r.press("arm", 3000), None);
        assert_eq!(r.tick(None, 3200), Tick::default());
    }
}
