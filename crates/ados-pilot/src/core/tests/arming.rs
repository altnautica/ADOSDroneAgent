//! Kill, arm and disarm are answered from the flight controller and sent
//! again until it answers; an action id acts once.

use ados_protocol::mavlink::ardupilotmega::{
    MavCmd, MavMessage, MavResult, MavSeverity, COMMAND_ACK_DATA, STATUSTEXT_DATA,
};
use ados_protocol::pilot::{ActionEcho, ActionReq, ActionResult, Request};

use super::harness::{World, FC_COMP, FC_SYS};
use crate::core::{Out, Reply};
use crate::modes::copter;

fn req(name: &str, id: Option<&str>) -> Request {
    Request::Action(ActionReq {
        name: name.into(),
        src: "gs-native".into(),
        args: None,
        id: id.map(Into::into),
    })
}

/// Ask for `name`: the token its answer will carry.
fn ask(w: &mut World, name: &str) -> u64 {
    match w.p.on_request(req(name, None), w.now) {
        Reply::Deferred(t) => t,
        other => panic!("{name}: {other:?}"),
    }
}

/// An arming command as `(param1, param2)`.
type Arming = (f32, f32);
const ARM: Arming = (1.0, 0.0);
const DISARM: Arming = (0.0, 0.0);
const KILL: Arming = (0.0, 21196.0);
/// Answers given, by token.
type Answers = Vec<(u64, ActionResult)>;

/// The arming commands sent and the answers given since the last call. The
/// scripted FC never sees the commands: every one is lost.
fn out(w: &mut World) -> (Vec<Arming>, Answers) {
    let (mut sent, mut answers) = (Vec::new(), Vec::new());
    for o in w.p.drain() {
        match o {
            Out::Mav(m) => {
                if let MavMessage::COMMAND_LONG(c) = *m {
                    if c.command == MavCmd::MAV_CMD_COMPONENT_ARM_DISARM {
                        sent.push((c.param1, c.param2));
                    }
                }
            }
            Out::Answer(t, a) => answers.push((t, a)),
            _ => {}
        }
    }
    (sent, answers)
}

/// Tick for `ms` with no word from the FC: each arming command with its time
/// from the start, and the answers.
fn silent(w: &mut World, ms: u64) -> (Vec<(u64, Arming)>, Answers) {
    let (mut sent, mut answers) = (Vec::new(), Vec::new());
    for t in (20..=ms).step_by(20) {
        w.now += 20;
        w.p.tick(w.now);
        let (s, a) = out(w);
        sent.extend(s.into_iter().map(|c| (t, c)));
        answers.extend(a);
    }
    (sent, answers)
}

fn ack(w: &mut World, result: MavResult) {
    let m = MavMessage::COMMAND_ACK(COMMAND_ACK_DATA {
        command: MavCmd::MAV_CMD_COMPONENT_ARM_DISARM,
        result,
    });
    w.p.on_fc(FC_SYS, FC_COMP, &m, w.now);
}

fn flying() -> World {
    let mut w = World::new();
    w.airborne(copter::GUIDED);
    out(&mut w);
    w
}

/// On the ground, disarmed, with the pilot's own readiness out of the way.
fn parked() -> World {
    let mut w = World::new();
    w.action("control_mode:fc_manual");
    w.run(200);
    out(&mut w);
    w
}

fn verdict(answers: &[(u64, ActionResult)]) -> Vec<(u64, bool, Option<&str>)> {
    answers
        .iter()
        .map(|(t, a)| (*t, a.ok, a.err.as_deref()))
        .collect()
}

#[test]
fn a_kill_is_sent_again_every_300_ms_until_the_fc_acks_it() {
    let mut w = flying();
    let t = ask(&mut w, "kill");
    assert_eq!(out(&mut w), (vec![KILL], vec![]));
    let (sent, answers) = silent(&mut w, 700);
    assert_eq!(sent, vec![(300, KILL), (600, KILL)]);
    assert!(answers.is_empty(), "no success before the FC answers");
    ack(&mut w, MavResult::MAV_RESULT_ACCEPTED);
    assert_eq!(verdict(&out(&mut w).1), vec![(t, true, None)]);
    assert_eq!(silent(&mut w, 1000), (vec![], vec![]));
}

#[test]
fn a_kill_the_fc_never_answers_fails_after_a_second_and_a_half() {
    let mut w = flying();
    let t = ask(&mut w, "kill");
    assert_eq!(out(&mut w), (vec![KILL], vec![]));
    let (sent, answers) = silent(&mut w, 1480);
    assert_eq!(
        sent,
        vec![(300, KILL), (600, KILL), (900, KILL), (1200, KILL)]
    );
    assert!(answers.is_empty());
    let (_, answers) = silent(&mut w, 20);
    assert_eq!(verdict(&answers), vec![(t, false, Some("fc_no_answer"))]);
    assert_eq!(silent(&mut w, 1000), (vec![], vec![]));
}

#[test]
fn a_lost_ack_is_answered_by_the_armed_state() {
    let mut w = flying();
    w.landed = true;
    w.feed();
    let t = ask(&mut w, "disarm");
    assert_eq!(out(&mut w).0, vec![DISARM]);
    w.now += 100;
    w.feed();
    assert!(out(&mut w).1.is_empty(), "the FC still reports armed");
    w.now += 100;
    w.armed = false;
    w.feed();
    assert_eq!(verdict(&out(&mut w).1), vec![(t, true, None)]);
}

#[test]
fn a_refused_arm_carries_the_fcs_reason_and_is_not_sent_again() {
    let mut w = parked();
    let t = ask(&mut w, "arm");
    assert_eq!(out(&mut w).0, vec![ARM]);
    w.now += 20;
    ack(&mut w, MavResult::MAV_RESULT_FAILED);
    let text = MavMessage::STATUSTEXT(STATUSTEXT_DATA {
        severity: MavSeverity::MAV_SEVERITY_CRITICAL,
        text: "Arm: Throttle too high".into(),
    });
    w.p.on_fc(FC_SYS, FC_COMP, &text, w.now);
    assert_eq!(silent(&mut w, 800), (vec![], vec![]));
    w.now += 20;
    w.feed();
    assert_eq!(
        verdict(&out(&mut w).1),
        vec![(t, false, Some("fc_refused:Arm: Throttle too high"))]
    );
}

/// The arm's late ack must not pass for the kill's.
#[test]
fn a_kill_over_an_unanswered_arm_waits_for_the_disarmed_state() {
    let mut w = parked();
    let arm = ask(&mut w, "arm");
    out(&mut w);
    silent(&mut w, 100);
    let kill = ask(&mut w, "kill");
    let (sent, answers) = out(&mut w);
    assert_eq!(sent, vec![KILL]);
    assert_eq!(verdict(&answers), vec![(arm, false, Some("busy"))]);
    // The FC took the arm; its ack and a HEARTBEAT from before it arrive.
    ack(&mut w, MavResult::MAV_RESULT_ACCEPTED);
    w.now += 20;
    w.feed();
    w.now += 80;
    w.armed = true;
    w.feed();
    assert!(out(&mut w).1.is_empty());
    let (sent, answers) = silent(&mut w, 200);
    assert_eq!(sent, vec![(200, KILL)], "the arm is never sent again");
    assert!(answers.is_empty());
    w.now += 100;
    w.armed = false;
    w.feed();
    assert_eq!(verdict(&out(&mut w).1), vec![(kill, true, None)]);
}

#[test]
fn an_action_id_acts_once_and_the_state_echoes_it() {
    let mut w = flying();
    let r = w.p.on_request(req("kill", Some("k1")), w.now);
    assert!(matches!(r, Reply::Deferred(_)));
    assert_eq!(out(&mut w).0, vec![KILL]);
    let echo = |ok: Option<bool>, err: Option<&str>| ActionEcho {
        id: "k1".into(),
        ok,
        err: err.map(Into::into),
    };
    assert_eq!(w.p.state(w.now).actions, vec![echo(None, None)]);
    w.now += 100;
    assert_eq!(
        w.p.on_request(req("kill", Some("k1")), w.now),
        Reply::None,
        "the first request carries the answer"
    );
    assert!(out(&mut w).0.is_empty(), "a repeat sends nothing");
    ack(&mut w, MavResult::MAV_RESULT_ACCEPTED);
    out(&mut w);
    assert_eq!(w.p.state(w.now).actions, vec![echo(Some(true), None)]);
    assert!(matches!(
        w.p.on_request(req("kill", Some("k1")), w.now),
        Reply::Action(a) if a.ok
    ));
    assert!(out(&mut w).0.is_empty());
    // Another press, and the same id from another surface instance.
    w.p.on_request(req("kill", Some("k2")), w.now);
    assert_eq!(out(&mut w).0, vec![KILL]);
    w.p.on_request_from(req("kill", Some("k2")), Some("tab-2"), w.now);
    assert_eq!(out(&mut w).0, vec![KILL]);
}

#[test]
fn a_refusal_is_echoed_with_its_reason_and_forgotten_after_a_while() {
    let mut w = flying();
    w.p.on_request(req("disarm", Some("d1")), w.now);
    let s = w.p.state(w.now);
    assert_eq!(s.actions[0].ok, Some(false));
    assert_eq!(s.actions[0].err.as_deref(), Some("not_landed"));
    w.run(5000);
    assert!(w.p.state(w.now).actions.is_empty());
}
