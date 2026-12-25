//! Temporary parameter values never outlive the step that wrote them: the
//! agent dies in flight at every stage, and the next engine on the same store
//! puts the FC's own values back while it is still armed.

use std::collections::BTreeMap;

use ados_protocol::mavlink::ardupilotmega::{MavMessage, MavType};
use serde_json::json;

use super::safety::{param_sets, plane, start_step};
use super::{air_ready, confirm_area, ritz_params, Sim, A};
use crate::setup::schema::{StepState, WizardState};
use crate::setup::Engine;

const LIMITS: [&str; 4] = ["THR_MAX", "TECS_CLMB_MAX", "TECS_SINK_MAX", "TECS_SINK_MIN"];

/// The agent restarts: a fresh engine over the same store and the same FC.
fn restart(s: Sim) -> Sim {
    let Sim { fc, now, _dir, .. } = s;
    Sim {
        e: Engine::new(_dir.path(), 1_794_268_800_000),
        fc,
        now,
        _dir,
    }
}

fn values(s: &Sim, names: &[&str]) -> Vec<f32> {
    names.iter().map(|n| s.fc.params[*n]).collect()
}

/// Restarts `s` in flight; every one of `names` is back at its value in
/// `before`, readiness is blocked until then and clear of it afterwards.
fn restored_after_restart(s: Sim, names: &[&str], before: &[f32], at: &str) -> Sim {
    assert!(s.fc.armed, "{at}: in flight");
    let mark = s.fc.sent.len();
    let mut s = restart(s);
    s.until(|s| s.e.uid.is_some(), 10_000);
    let need = s.e.setup_needed(s.now).expect(at);
    assert!(
        names.iter().any(|n| need.msg.contains(n)),
        "{at}: {}",
        need.msg
    );
    s.until(|s| values(s, names) == before, 10_000);
    s.run(200);
    assert!(s.fc.armed, "{at}: put back while armed");
    assert!(s.e.params().journal().is_empty(), "{at}");
    assert!(!put_back_named(&s), "{at}: readiness clear");
    // Nothing is left for the next restart, and nothing more is written.
    let sent = s.fc.sent.len();
    let mut s = restart(s);
    s.run(5_000);
    for n in names {
        assert_eq!(param_sets(&s, sent, n), Vec::<f32>::new(), "{at}: {n}");
    }
    assert!(!param_sets(&s, mark, "THR_MAX").contains(&0.0), "{at}");
    s
}

fn put_back_named(s: &Sim) -> bool {
    s.e.setup_needed(s.now)
        .is_some_and(|n| n.msg.contains("put back"))
}

#[test]
fn an_agent_death_at_any_tecs_stage_puts_every_limit_back() {
    let before = values(&plane(), &LIMITS);
    type At = (&'static str, fn(&Sim) -> bool);
    let stages: [At; 4] = [
        ("climb", |s| s.fc.params["TECS_CLMB_MAX"] == 20.0),
        ("idle glide", |s| s.fc.params["THR_MAX"] == 0.0),
        ("idle dive", |s| s.fc.params["TECS_SINK_MIN"] != 2.0),
        ("limits settling", |s| {
            s.fc.params["THR_MAX"] == 100.0 && s.fc.params["TECS_SINK_MIN"] != 2.0
        }),
    ];
    for (at, reached) in stages {
        let mut s = plane();
        start_step(&mut s, "tecs_measure");
        s.until(reached, 400_000);
        restored_after_restart(s, &LIMITS, &before, at);
    }
}

#[test]
fn a_temporary_value_is_on_disk_before_it_is_sent() {
    let mut s = plane();
    start_step(&mut s, "tecs_measure");
    let uid = s.e.uid.clone().unwrap();
    s.until(
        |s| {
            let sent = !param_sets(s, 0, "THR_MAX").is_empty();
            let filed = s.e.store.load(&uid).put_back.get("THR_MAX") == Some(&100.0);
            assert!(filed || !sent, "THR_MAX sent before it was filed");
            sent
        },
        240_000,
    );
}

#[test]
fn a_lost_reply_does_not_hide_a_changed_value() {
    // THR_MAX 0 lands but its reply is lost, so the engine last heard 100.
    let mut s = plane();
    s.fc.script.unacked_params = vec!["THR_MAX".into()];
    start_step(&mut s, "tecs_measure");
    s.until(|s| s.fc.params["THR_MAX"] == 0.0, 240_000);
    // Dead in flight: the put-back is repeated until the FC confirms it.
    let mut s = restart(s);
    s.until(|s| s.fc.params["THR_MAX"] == 100.0, 10_000);
    s.run(8_000);
    assert!(put_back_named(&s), "unconfirmed: still blocked");
    s.fc.script.unacked_params.clear();
    s.until(|s| s.e.params().journal().is_empty(), 10_000);
    assert!(!put_back_named(&s));
    assert_eq!(s.fc.params["THR_MAX"], 100.0);
}

#[test]
fn a_completed_step_keeps_its_measured_limits() {
    let mut s = plane();
    start_step(&mut s, "tecs_measure");
    s.until(|s| s.e.current_view().is_none(), 400_000);
    assert_eq!(s.step_state(A, "tecs_measure"), StepState::Done);
    assert_eq!(s.fc.params["THR_MAX"], 100.0);
    let measured = values(&s, &LIMITS);
    assert_ne!(measured, values(&plane(), &LIMITS));
    let mut s = restart(s);
    s.run(5_000);
    assert_eq!(values(&s, &LIMITS), measured);
    assert!(!put_back_named(&s));
}

#[test]
fn without_a_journal_on_disk_no_temporary_value_is_sent() {
    let mut s = plane();
    assert_eq!(s.e.run_step(A, "tecs_measure", s.now)["ok"], json!(true));
    s.run(200);
    // The aircraft's state directory becomes unwritable (a file in its place).
    let dir = s._dir.path().join(s.e.uid.clone().unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, b"").unwrap();
    s.act(A, "tecs_measure", "start", json!({}));
    s.until(|s| s.state() == Some(StepState::Failed), 240_000);
    assert_eq!(
        s.e.current_view().unwrap().blockers,
        ["setup.blocker.param_write_failed"]
    );
    for n in LIMITS {
        assert_eq!(param_sets(&s, 0, n), Vec::<f32>::new(), "{n}");
    }
}

#[test]
fn a_vtol_guided_hover_setting_survives_death_and_abort_in_forward_flight() {
    let vtol = || {
        let mut p = ritz_params();
        p.insert("Q_GUIDED_MODE".into(), 1.0);
        let mut s = Sim::new(MavType::MAV_TYPE_VTOL_TAILSITTER_DUOROTOR, p);
        s.e.state.ground.state = WizardState::Done;
        confirm_area(&mut s);
        start_step(&mut s, "trim_air");
        s
    };
    // While the transition is asked for, and in forward flight.
    type Reached = fn(&Sim) -> bool;
    let stages: [(&str, Reached); 2] = [
        ("transition", |s| s.fc.params["Q_GUIDED_MODE"] == 0.0),
        ("forward flight", |s| s.fc.vtol_fw),
    ];
    for (at, reached) in stages {
        let mut s = vtol();
        s.until(reached, 240_000);
        restored_after_restart(s, &["Q_GUIDED_MODE"], &[1.0], at);
        // The FC's own failsafe ends the run in the same place.
        let mut s = vtol();
        s.until(reached, 240_000);
        // Past the GUIDED target sent with it, which would change the mode.
        s.run(500);
        s.fc.custom_mode = 11;
        s.run(5_000);
        assert!(s.e.current_view().is_none(), "{at}: run ended");
        assert_eq!(s.fc.params["Q_GUIDED_MODE"], 1.0, "{at}");
        assert!(!put_back_named(&s), "{at}");
    }
}

#[test]
fn the_air_wizard_waits_for_values_still_going_back() {
    let mut s = air_ready();
    s.fc.script.unacked_params = vec!["ATC_RAT_RLL_P".into()];
    s.e.params
        .load_journal(&BTreeMap::from([("ATC_RAT_RLL_P".to_string(), 0.2)]));
    s.run(200);
    let r = s.e.run_step(A, "autotune", s.now);
    assert_eq!(r["err"], json!("params_put_back"), "{r}");
    s.fc.script.unacked_params.clear();
    s.until(|s| s.e.params().journal().is_empty(), 10_000);
    assert_eq!(s.e.run_step(A, "autotune", s.now)["ok"], json!(true));
}

#[test]
fn a_journaled_parameter_this_firmware_lacks_is_dropped() {
    let mut s = plane();
    s.e.params
        .load_journal(&BTreeMap::from([("GONE_MAX".to_string(), 7.0)]));
    s.run(200);
    assert!(s.e.params().journal().is_empty());
    assert!(!s
        .fc
        .sent
        .iter()
        .any(|m| matches!(m, MavMessage::PARAM_SET(p)
        if p.param_id.to_str().unwrap_or("").starts_with("GONE_MAX"))));
}
