//! Setup engine tests against the scripted fake FC.

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavMessage, MavType};
use serde_json::{json, Map, Value};

use super::doublets::Doublets;
use super::fake_fc::{ap_copter_params, ap_plane_params, FakeFc, TICK};
use super::fcstate::Class;
use super::out::Effect;
use super::schema::{StepState, WizardId, WizardState};
use super::takeoff_gate::{open_area_m, AreaClear};
use super::Engine;

struct Sim {
    e: Engine,
    fc: FakeFc,
    now: u64,
    _dir: tempfile::TempDir,
}

impl Sim {
    fn new(mav_type: MavType, params: std::collections::BTreeMap<String, f32>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Sim {
            e: Engine::new(dir.path(), 1_794_268_800_000),
            fc: FakeFc::new(mav_type, params),
            now: 0,
            _dir: dir,
        };
        // FC identified and parameters loaded.
        s.until(|s| s.e.uid.is_some() && s.e.params.complete(), 20_000);
        s
    }

    fn copter() -> Self {
        Sim::new(MavType::MAV_TYPE_QUADROTOR, ap_copter_params())
    }

    fn run(&mut self, ms: u64) {
        let end = self.now + ms;
        while self.now < end {
            self.now += TICK;
            self.fc.step(&mut self.e, self.now);
            self.check_placeholders();
        }
    }

    fn until(&mut self, cond: impl Fn(&Sim) -> bool, max_ms: u64) {
        let end = self.now + max_ms;
        while !cond(self) {
            assert!(
                self.now < end,
                "condition not met in {max_ms} ms; step: {:?}; params idle {} complete {}",
                self.e
                    .current_view()
                    .map(|v| (v.step, v.state, v.blockers, v.body_key, v.live)),
                self.e.params.idle(),
                self.e.params.complete()
            );
            self.now += TICK;
            self.fc.step(&mut self.e, self.now);
            self.check_placeholders();
        }
    }

    /// Every `{arg}` in a string the running step names (title, body with the
    /// spec's fallback to `setup.<step>.body`, the live question, blockers) is
    /// in the step's `args`, so no surface ever shows a literal `{n}`.
    fn check_placeholders(&self) {
        let Some(v) = self.e.current_view() else {
            return;
        };
        let strings = &SETUP_STRINGS["strings"];
        let mut keys = vec![v.title_key.clone(), v.body_key.clone()];
        if strings.get(&v.body_key).is_none() {
            keys.push(format!("setup.{}.body", v.step));
        }
        if let Some(q) = v.live.get("question_key").and_then(Value::as_str) {
            keys.push(q.to_string());
        }
        keys.extend(v.blockers.iter().cloned());
        for k in keys {
            let Some(text) = strings.get(&k).and_then(Value::as_str) else {
                continue;
            };
            for ph in placeholders(text) {
                assert!(
                    v.args.contains_key(&ph),
                    "step {} state {:?}: `{k}` = {text:?} interpolates {{{ph}}} but args are {:?}",
                    v.step,
                    v.state,
                    v.args.keys().collect::<Vec<_>>()
                );
            }
        }
    }
}

static SETUP_STRINGS: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../web-shared/src/cockpit-spec/setup-strings.json"
    ))
    .expect("setup-strings.json parses")
});

/// The `{name}` placeholders of a spec string.
fn placeholders(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let name = &after[..close];
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            out.push(name.to_string());
        }
        rest = &after[close + 1..];
    }
    out
}

impl Sim {
    fn step_id(&self) -> Option<String> {
        self.e.current_view().map(|v| v.step)
    }

    fn state(&self) -> Option<StepState> {
        self.e.current_view().map(|v| v.state)
    }

    fn wait_step(&mut self, id: &str, state: StepState) {
        let id = id.to_string();
        self.until(
            move |s| s.step_id().as_deref() == Some(id.as_str()) && s.state() == Some(state),
            60_000,
        );
    }

    fn act(&mut self, w: WizardId, step: &str, action: &str, args: Value) -> Value {
        let args: Map<String, Value> = args.as_object().cloned().unwrap_or_default();
        let r = self.e.action(w, step, action, &args, self.now);
        assert_eq!(r["ok"], json!(true), "{step}/{action}: {r}");
        r
    }

    fn sent_cmds(&self, cmd: MavCmd) -> Vec<[f32; 7]> {
        self.fc
            .sent
            .iter()
            .filter_map(|m| match m {
                MavMessage::COMMAND_LONG(c) if c.command == cmd => Some([
                    c.param1, c.param2, c.param3, c.param4, c.param5, c.param6, c.param7,
                ]),
                _ => None,
            })
            .collect()
    }

    fn result(&self, w: WizardId, step: &str) -> Value {
        let v = self.e.view(self.now);
        let wz = v.wizards.iter().find(|x| x.id == w).unwrap();
        let s = wz.steps.iter().find(|s| s.step == step).unwrap();
        serde_json::to_value(&s.result).unwrap()
    }

    fn step_state(&self, w: WizardId, step: &str) -> StepState {
        let v = self.e.view(self.now);
        v.wizards
            .iter()
            .find(|x| x.id == w)
            .unwrap()
            .steps
            .iter()
            .find(|s| s.step == step)
            .unwrap()
            .state
    }

    fn param(&self, n: &str) -> f32 {
        self.fc.params[n]
    }
}

const G: WizardId = WizardId::Ground;
const A: WizardId = WizardId::Air;

/// Accel through all six poses: the engine shows each pose the FC asks for
/// and answers with the same pose.
fn do_accel(s: &mut Sim) {
    do_accel_shown_as(s, "accel_");
}

/// [`do_accel`], each pose shown by the picture `<prefix><pose>`.
fn do_accel_shown_as(s: &mut Sim, prefix: &'static str) {
    s.wait_step("accel", StepState::WaitingUser);
    s.act(G, "accel", "start", json!({}));
    for pose in 1..=6u8 {
        s.until(
            move |s| {
                s.e.current_view().is_some_and(|v| {
                    v.state == StepState::WaitingUser
                        && v.live.get("pose").is_some()
                        && v.image.as_deref().and_then(|i| i.strip_prefix(prefix))
                            == Some(
                                ["", "level", "left", "right", "nose_down", "nose_up", "back"]
                                    [pose as usize],
                            )
                }) && s.fc_pose() == Some(pose)
            },
            5_000,
        );
        s.act(G, "accel", "next_pose", json!({}));
    }
}

impl Sim {
    fn fc_pose(&self) -> Option<u8> {
        self.sent_cmds(MavCmd::MAV_CMD_ACCELCAL_VEHICLE_POS)
            .len()
            .checked_add(1)
            .map(|n| n as u8)
    }
}

/// Detect reports the parameters the FC sent in this download, not every name
/// the store has ever held: a name left from an earlier table (a firmware
/// change, a removed feature) made "Parameters read" exceed the FC's count.
#[test]
fn detect_counts_the_parameters_downloaded_not_every_name_seen() {
    let mut s = Sim::copter();
    s.e.params.seed("STALE_FROM_AN_OLDER_TABLE", 1.0);
    let r = s.e.start(G, s.now);
    assert_eq!(r["ok"], json!(true), "{r}");
    s.wait_step("frame", StepState::WaitingUser);
    assert_eq!(s.result(G, "detect")["params"], json!(s.fc.params.len()));
}

/// The calibration poses show the airframe on the bench: a plane for a plane
/// and a VTOL, whose level pose is flat, not a plane's cruise attitude.
#[test]
fn calibration_pictures_show_the_vehicle() {
    let mut vtol = ap_plane_params();
    vtol.insert("Q_ENABLE".into(), 1.0);
    for (mav_type, params, accel, level, compass) in [
        (
            MavType::MAV_TYPE_QUADROTOR,
            ap_copter_params(),
            "accel_",
            "accel_level",
            "compass_rotate",
        ),
        (
            MavType::MAV_TYPE_FIXED_WING,
            ap_plane_params(),
            "accel_plane_",
            "level_plane",
            "compass_rotate_plane",
        ),
        (
            MavType::MAV_TYPE_FIXED_WING,
            vtol,
            "accel_plane_",
            "accel_plane_level",
            "compass_rotate_plane",
        ),
    ] {
        let mut s = Sim::new(mav_type, params);
        for (step, image) in [("level", level), ("compass", compass)] {
            let r = s.e.run_step(G, step, s.now);
            assert_eq!(r["ok"], json!(true), "{step}: {r}");
            assert_eq!(s.e.current_view().unwrap().image.as_deref(), Some(image));
            s.act(G, step, "skip", json!({}));
        }
        let r = s.e.run_step(G, "accel", s.now);
        assert_eq!(r["ok"], json!(true), "{r}");
        do_accel_shown_as(&mut s, accel);
        s.until(|s| s.step_state(G, "accel") == StepState::Done, 5_000);
    }
}

#[test]
fn full_ground_copter_flow() {
    let mut s = Sim::copter();
    let r = s.e.start(G, s.now);
    assert_eq!(r["ok"], json!(true), "{r}");
    // detect
    s.wait_step("frame", StepState::WaitingUser);
    assert_eq!(s.step_state(G, "detect"), StepState::Done);
    assert_eq!(s.result(G, "detect")["vehicle_class"], json!("multirotor"));
    // A snapshot exists before the first parameter-changing step.
    let snaps = s.e.view(s.now).report.snapshots;
    assert_eq!(snaps.len(), 1);
    s.act(
        G,
        "frame",
        "apply",
        json!({"frame_class": 1, "frame_type": 1, "prop_in": 10, "motor_kv": 900, "cells": 4}),
    );
    do_accel(&mut s);
    s.wait_step("level", StepState::WaitingUser);
    assert_eq!(s.step_state(G, "accel"), StepState::Done);
    s.act(G, "level", "start", json!({}));
    s.wait_step("compass", StepState::WaitingUser);
    s.act(G, "compass", "start", json!({}));
    s.wait_step("outputs", StepState::WaitingUser);
    assert_eq!(s.fc.reboots, 1, "compass reboots the FC");
    // No RC lane: radio and the ADOS switch are skipped.
    assert_eq!(s.step_state(G, "radio"), StepState::Skipped);
    assert_eq!(s.step_state(G, "rc_ados_switch"), StepState::Skipped);
    for _ in 0..4 {
        s.act(G, "outputs", "test", json!({}));
        s.until(
            |s| {
                s.e.current_view().unwrap().live.get("question_key")
                    == Some(&json!("setup.question.motor_position"))
            },
            5_000,
        );
        s.act(G, "outputs", "answer_yes", json!({}));
        s.act(G, "outputs", "answer_yes", json!({}));
    }
    let tests = s.sent_cmds(MavCmd::MAV_CMD_DO_MOTOR_TEST);
    assert_eq!(
        tests.iter().map(|p| p[0] as u8).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert!(tests.iter().all(|p| p[2] == 5.0 && p[3] == 2.0));
    s.wait_step("battery", StepState::WaitingUser);
    s.act(
        G,
        "battery",
        "apply",
        json!({"capacity_mah": 5000, "measured_v": 16.4}),
    );
    s.wait_step("initial_params", StepState::WaitingUser);
    assert!((s.param("BATT_VOLT_MULT") - 10.1 * 16.4 / 16.0).abs() < 1e-3);
    assert_eq!(s.param("BATT_CAPACITY"), 5000.0);
    s.act(G, "initial_params", "apply", json!({"chemistry": "lipo"}));
    s.wait_step("ados_profile", StepState::WaitingUser);
    // 10 in props: Mission Planner's initial-tune formulas.
    assert_eq!(s.param("INS_GYRO_FILTER"), 42.0);
    assert_eq!(s.param("ATC_ACCEL_P_MAX"), 116_700.0);
    assert_eq!(s.param("ATC_ACCEL_Y_MAX"), 27_000.0);
    assert_eq!(s.param("ATC_RAT_RLL_FLTD"), 21.0);
    assert_eq!(s.param("MOT_THST_EXPO"), 0.6);
    assert!((s.param("MOT_BAT_VOLT_MAX") - 16.8).abs() < 1e-4);
    // No ESC telemetry: the static notch waits for the air wizard.
    assert_eq!(s.step_state(G, "notch_static"), StepState::Skipped);
    assert!(s.e.data().notch_deferred);
    s.act(G, "ados_profile", "apply", json!({}));
    s.wait_step("ados_intro", StepState::WaitingUser);
    assert_eq!(s.param("MAV_GCS_SYSID"), 1.0);
    assert_eq!(s.param("FS_GCS_ENABLE"), 4.0);
    assert_eq!(s.param("FS_GCS_TIMEOUT"), 3.0);
    assert_eq!(s.param("BATT_FS_LOW_ACT"), 4.0);
    // The fake FC's table carries none of the guided, avoidance, SmartRTL,
    // attitude-input or lift-off parameters, so nothing that needs a reboot
    // changed.
    assert_eq!(
        s.result(G, "ados_profile")["absent"],
        json!([
            "FS_THR_ENABLE",
            "GUID_TIMEOUT",
            "OA_TYPE",
            "AVOID_ENABLE",
            "AVOID_MARGIN",
            "AVOID_BEHAVE",
            "PRX1_TYPE",
            "SRTL_POINTS",
            "SRTL_ACCURACY",
            "ATC_INPUT_TC",
            "GUID_OPTIONS",
            "GCS_PID_MASK"
        ])
    );
    assert_eq!(s.result(G, "ados_profile")["rebooted"], json!(false));
    s.act(G, "ados_intro", "use_ados", json!({}));
    s.run(100);
    assert_eq!(s.e.wizard_state(G), WizardState::Done);
    assert!(s.fc.effects.contains(&Effect::SetControlMode("ados")));
    assert_eq!(s.e.setup_needed(s.now), None);
    // Persisted: a fresh engine on the same directory sees the completed wizard.
    let mut e2 = Engine::new(s._dir.path(), 0);
    let mut fc2 = FakeFc::new(MavType::MAV_TYPE_QUADROTOR, ap_copter_params());
    let mut t = 0;
    while e2.uid.is_none() {
        t += TICK;
        fc2.step(&mut e2, t);
    }
    assert_eq!(e2.wizard_state(G), WizardState::Done);
}

/// Run `ados_profile` on its own and apply it; the battery actions written.
fn apply_profile(params: std::collections::BTreeMap<String, f32>) -> (f32, f32) {
    apply_profile_in(ados_protocol::pilot::PlaceClass::Open, params)
}

/// [`apply_profile`] with the pilot's place class `place`.
fn apply_profile_in(
    place: ados_protocol::pilot::PlaceClass,
    params: std::collections::BTreeMap<String, f32>,
) -> (f32, f32) {
    let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, params);
    s.fc.inputs.place_class = place;
    // One tick hands the engine the pilot's inputs.
    s.run(TICK);
    assert_eq!(s.e.run_step(G, "ados_profile", s.now)["ok"], json!(true));
    s.wait_step("ados_profile", StepState::WaitingUser);
    s.act(G, "ados_profile", "apply", json!({}));
    s.until(|s| s.e.current_view().is_none(), 30_000);
    (s.param("BATT_FS_LOW_ACT"), s.param("BATT_FS_CRT_ACT"))
}

/// A confined place on external nav: a low battery retraces the flown path
/// (SmartRTL, Land when it has none), never landing in place next to the
/// furniture or walls it flew by. Critical stays Land.
#[test]
fn ados_profile_sets_smart_rtl_or_land_in_a_confined_place_on_external_nav() {
    use ados_protocol::pilot::PlaceClass;
    let mut p = ap_copter_params();
    p.insert("EK3_SRC1_POSXY".into(), 6.0);
    assert_eq!(
        apply_profile_in(PlaceClass::Confined, p.clone()),
        (4.0, 1.0)
    );
    // GPS on the boot set, external nav on a later one.
    let mut q = ap_copter_params();
    q.insert("EK3_SRC1_POSXY".into(), 3.0);
    q.insert("EK3_SRC2_POSXY".into(), 6.0);
    assert_eq!(apply_profile_in(PlaceClass::Confined, q), (4.0, 1.0));
    // The same vehicle in an open place keeps Land.
    assert_eq!(apply_profile_in(PlaceClass::Open, p), (1.0, 1.0));
    // Confined without external nav (optical flow alone) keeps Land.
    let mut f = ap_copter_params();
    f.insert("EK3_SRC1_POSXY".into(), 0.0);
    assert_eq!(apply_profile_in(PlaceClass::Confined, f), (1.0, 1.0));
}

/// Run `initial_params` on a 10 in, 4S copter with `BATT_CAPACITY`
/// `capacity`; the parameters after it.
fn initial_params_with_capacity(capacity: f32) -> Sim {
    let mut p = ap_copter_params();
    p.insert("BATT_CAPACITY".into(), capacity);
    let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
    s.e.state.data.prop_in = Some(10.0);
    s.e.state.data.cells = Some(4.0);
    s.e.run_step(G, "initial_params", s.now);
    s.wait_step("initial_params", StepState::WaitingUser);
    s.act(G, "initial_params", "apply", json!({"chemistry": "lipo"}));
    s.until(|s| s.e.current_view().is_none(), 10_000);
    assert_eq!(s.step_state(G, "initial_params"), StepState::Done);
    s
}

/// The reserve on charge used: low at 30 % and critical at 15 % of the
/// pack's capacity, the raw-voltage levels kept as the backstop.
#[test]
fn initial_params_sets_the_capacity_reserve() {
    let s = initial_params_with_capacity(5000.0);
    assert_eq!(s.param("BATT_LOW_MAH"), 1500.0);
    assert_eq!(s.param("BATT_CRT_MAH"), 750.0);
    assert!((s.param("BATT_LOW_VOLT") - 14.4).abs() < 1e-4);
    assert!((s.param("BATT_CRT_VOLT") - 14.0).abs() < 1e-4);
    assert_eq!(
        s.result(G, "initial_params")["params"]["BATT_LOW_MAH"],
        json!(1500.0)
    );
    // No capacity: a level in mAh would trip at once (ArduPilot counts the
    // capacity left as BATT_CAPACITY less the charge used), so none is
    // written and the readiness item warns.
    let s = initial_params_with_capacity(0.0);
    assert_eq!(s.param("BATT_LOW_MAH"), 0.0);
    assert_eq!(s.param("BATT_CRT_MAH"), 0.0);
    assert!((s.param("BATT_LOW_VOLT") - 14.4).abs() < 1e-4);
}

/// A new pack's capacity in the `battery` step moves the levels on charge
/// used with it: levels left from a 2200 mAh pack would be 4.4 % and 2.2 %
/// of a 10000 mAh one, and the pilot's reserve reads its trigger from them.
#[test]
fn the_battery_step_moves_the_capacity_reserve_with_the_capacity() {
    let mut p = ap_copter_params();
    p.insert("BATT_CAPACITY".into(), 2200.0);
    p.insert("BATT_LOW_MAH".into(), 440.0);
    p.insert("BATT_CRT_MAH".into(), 220.0);
    let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
    s.e.run_step(G, "battery", s.now);
    s.wait_step("battery", StepState::WaitingUser);
    s.act(
        G,
        "battery",
        "apply",
        json!({"capacity_mah": 10000, "measured_v": 0}),
    );
    s.until(|s| s.e.current_view().is_none(), 30_000);
    assert_eq!(s.step_state(G, "battery"), StepState::Done);
    assert_eq!(s.param("BATT_CAPACITY"), 10000.0);
    assert_eq!(s.param("BATT_LOW_MAH"), 3000.0);
    assert_eq!(s.param("BATT_CRT_MAH"), 1500.0);
}

/// The battery step keeps an operator's reserve above the floor: a 40 % low
/// and 20 % critical on an unchanged capacity (a voltage-only
/// recalibration) stay, and move with the capacity as shares of it; a level
/// under its floor (30 % / 15 %) rises to it.
#[test]
fn the_battery_step_keeps_a_reserve_above_the_floor() {
    let run = |low: f32, crt: f32, capacity: f32| {
        let mut p = ap_copter_params();
        p.insert("BATT_CAPACITY".into(), 5000.0);
        p.insert("BATT_LOW_MAH".into(), low);
        p.insert("BATT_CRT_MAH".into(), crt);
        let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
        s.e.run_step(G, "battery", s.now);
        s.wait_step("battery", StepState::WaitingUser);
        s.act(
            G,
            "battery",
            "apply",
            json!({"capacity_mah": capacity, "measured_v": 0}),
        );
        s.until(|s| s.e.current_view().is_none(), 30_000);
        assert_eq!(s.step_state(G, "battery"), StepState::Done);
        (s.param("BATT_LOW_MAH"), s.param("BATT_CRT_MAH"))
    };
    assert_eq!(run(2000.0, 1000.0, 5000.0), (2000.0, 1000.0));
    assert_eq!(run(2000.0, 1000.0, 10000.0), (4000.0, 2000.0));
    assert_eq!(run(1000.0, 500.0, 5000.0), (1500.0, 750.0));
    // A critical level at or above low falls back to its floor.
    assert_eq!(run(0.0, 2000.0, 5000.0), (1500.0, 750.0));
}

#[test]
fn ados_profile_sets_land_on_a_copter_without_gnss() {
    // GNSS: low = SmartRTL or Land, critical = Land.
    let mut p = ap_copter_params();
    p.insert("EK3_SRC1_POSXY".into(), 3.0);
    assert_eq!(apply_profile(p), (4.0, 1.0));
    // External nav as the position source: Land for both, since RTL climbs.
    let mut p = ap_copter_params();
    p.insert("EK3_SRC1_POSXY".into(), 6.0);
    assert_eq!(apply_profile(p), (1.0, 1.0));
    // GPS disabled.
    let mut p = ap_copter_params();
    p.insert("GPS1_TYPE".into(), 0.0);
    assert_eq!(apply_profile(p), (1.0, 1.0));
}

/// GPS on the boot set, external nav on a later set (Navigation switches to
/// it in flight): the wizard writes Land, the value the readiness item
/// accepts for that vehicle, so Fix settles the item.
#[test]
fn ados_profile_and_readiness_agree_on_a_later_external_nav_set() {
    let mut p = ap_copter_params();
    p.insert("EK3_SRC1_POSXY".into(), 3.0);
    p.insert("EK3_SRC2_POSXY".into(), 6.0);
    let (low, crt) = apply_profile(p.clone());
    assert_eq!((low, crt), (1.0, 1.0));
    let mut fc = crate::fc::FcState {
        firmware: Some(crate::fc_profile::Firmware::Ardupilot),
        mav_type: 2,
        ..Default::default()
    };
    for (k, v) in [
        ("BATT_MONITOR", 4.0),
        ("BATT_LOW_VOLT", 14.0),
        ("BATT_CRT_VOLT", 12.8),
        ("BATT_FS_LOW_ACT", low),
        ("BATT_FS_CRT_ACT", crt),
        ("EK3_SRC1_POSXY", 3.0),
        ("EK3_SRC2_POSXY", 6.0),
    ] {
        fc.params.insert(k.into(), v);
    }
    let r = crate::batt_failsafe::item_for(
        &fc,
        ados_protocol::pilot::ControlMode::Ados,
        ados_protocol::pilot::PlaceClass::Open,
    );
    assert!(r.ok, "{r:?}");
}

/// The avoidance and return rows of the copter profile, at their targets.
const RETURN_ROWS: [(&str, f32); 6] = [
    ("OA_TYPE", 0.0),
    ("AVOID_ENABLE", 2.0),
    ("FS_GCS_ENABLE", 4.0),
    ("FS_THR_ENABLE", 5.0),
    ("SRTL_POINTS", 500.0),
    ("SRTL_ACCURACY", 2.0),
];

/// A copter whose table already matches the profile except for `differ`,
/// with the `ados_profile` step waiting for the operator.
fn profile_waiting(differ: &[(&str, f32)], drop: &[&str]) -> Sim {
    let mut p = ap_copter_params();
    let profile = crate::fc_profile::fc_profile(
        crate::fc_profile::Firmware::Ardupilot,
        ados_protocol::pilot::VehicleClass::Multirotor,
    );
    for row in profile {
        p.insert(row.name.into(), row.value);
    }
    for (n, v) in RETURN_ROWS.iter().chain(differ) {
        p.insert((*n).into(), *v);
    }
    for n in drop {
        p.remove(*n);
    }
    let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
    s.e.run_step(G, "ados_profile", s.now);
    s.wait_step("ados_profile", StepState::WaitingUser);
    s
}

/// The profile's text says what the rows written for this vehicle do, and the
/// restart text wins while the controller restarts.
#[test]
fn ados_profile_text_fits_the_vehicle() {
    let mut vtol = ap_plane_params();
    vtol.insert("Q_ENABLE".into(), 1.0);
    for (mut s, body) in [
        (Sim::copter(), "setup.ados_profile.body"),
        (
            Sim::new(MavType::MAV_TYPE_FIXED_WING, ap_plane_params()),
            "setup.ados_profile.body.plane",
        ),
        (
            Sim::new(MavType::MAV_TYPE_FIXED_WING, vtol),
            "setup.ados_profile.body.plane",
        ),
        (measured::px4_quad(), "setup.ados_profile.body.px4"),
    ] {
        let r = s.e.run_step(G, "ados_profile", s.now);
        assert_eq!(r["ok"], json!(true), "{body}: {r}");
        assert_eq!(s.e.current_view().unwrap().body_key, body);
        s.check_placeholders();
    }
    let core = super::step::StepCore {
        body_variant: Some("plane"),
        phase_key: Some("rebooting".into()),
        ..Default::default()
    };
    assert_eq!(
        core.view(G, "ados_profile").body_key,
        "setup.ados_profile.body.rebooting"
    );
}

/// The `params` row of the waiting `ados_profile` step named `name`.
fn profile_row(s: &Sim, name: &str) -> Value {
    let v = s.e.current_view().expect("ados_profile waiting");
    v.args["params"]
        .as_array()
        .expect("params rows")
        .iter()
        .find(|r| r["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("no {name} row"))
}

/// Runs `ados_profile` on a copter whose table already matches the profile
/// except for `differ`, and returns the finished sim. The step's `have`
/// values are the FC's before the write, and its `reboots` the outcome.
fn apply_profile_differing(differ: &[(&str, f32)]) -> Sim {
    let mut s = profile_waiting(differ, &[]);
    for (n, v) in differ {
        assert_eq!(profile_row(&s, n)["have"], json!(v), "{n} current value");
    }
    let reboots = s.e.current_view().expect("waiting").args["reboots"].clone();
    s.act(G, "ados_profile", "apply", json!({}));
    s.until(|s| s.e.current_view().is_none(), 30_000);
    assert_eq!(s.step_state(G, "ados_profile"), StepState::Done);
    for (n, v) in RETURN_ROWS {
        assert_eq!(s.param(n), v, "{n} written");
    }
    assert_eq!(s.result(G, "ados_profile")["absent"], json!([]));
    assert_eq!(
        s.result(G, "ados_profile")["rebooted"],
        reboots,
        "{differ:?}: reboots told in advance"
    );
    s
}

/// Each row carries the FC's value; a row the FC lacks has `have: null`, and
/// a table whose boot-time rows match does not reboot.
#[test]
fn ados_profile_rows_show_the_current_value() {
    let s = profile_waiting(&[("SRTL_POINTS", 300.0)], &["OA_TYPE"]);
    let row = profile_row(&s, "SRTL_POINTS");
    assert_eq!(
        (row["have"].clone(), row["value"].clone()),
        (json!(300.0), json!(500.0))
    );
    assert_eq!(profile_row(&s, "OA_TYPE")["have"], Value::Null);
    let args = s.e.current_view().expect("waiting").args;
    assert_eq!(args["reboots"], json!(true), "SRTL_POINTS is read at boot");

    let s = profile_waiting(&[], &[]);
    let args = s.e.current_view().expect("waiting").args;
    assert_eq!(args["reboots"], json!(false));
    for (n, _) in RETURN_ROWS {
        let row = profile_row(&s, n);
        assert_eq!(row["have"], row["value"], "{row}: already set");
    }
}

#[test]
fn ados_profile_reboots_when_a_boot_time_row_changed() {
    for differ in [
        &[("OA_TYPE", 1.0)][..],
        &[("SRTL_POINTS", 300.0)],
        &[
            ("OA_TYPE", 1.0),
            ("SRTL_POINTS", 300.0),
            ("AVOID_ENABLE", 7.0),
        ],
    ] {
        let s = apply_profile_differing(differ);
        assert_eq!(s.fc.reboots, 1, "{differ:?} needs one reboot");
        assert_eq!(s.result(G, "ados_profile")["rebooted"], json!(true));
    }
}

#[test]
fn ados_profile_skips_the_reboot_for_runtime_rows() {
    let s = apply_profile_differing(&[
        ("FS_GCS_ENABLE", 1.0),
        ("FS_THR_ENABLE", 1.0),
        ("AVOID_ENABLE", 7.0),
        ("SRTL_ACCURACY", 1.0),
    ]);
    assert_eq!(s.fc.reboots, 0, "runtime rows apply without a reboot");
    assert_eq!(s.result(G, "ados_profile")["rebooted"], json!(false));
}

/// The proximity backstop over ArduCopter's defaults (a fresh FC) and over
/// the profile before the backstop (avoidance off): every row written, and
/// one reboot for `PRX1_TYPE`, which the FC reads at boot only.
#[test]
fn ados_profile_writes_the_backstop_on_a_fresh_and_an_upgraded_fc() {
    for avoid_enable in [3.0, 0.0] {
        let s = apply_profile_differing(&[
            ("AVOID_ENABLE", avoid_enable),
            ("AVOID_MARGIN", 2.0),
            ("AVOID_BEHAVE", 0.0),
            ("PRX1_TYPE", 0.0),
        ]);
        for (n, v) in [
            ("AVOID_ENABLE", 2.0),
            ("AVOID_MARGIN", 1.0),
            ("AVOID_BEHAVE", 1.0),
            ("PRX1_TYPE", 2.0),
        ] {
            assert_eq!(s.param(n), v, "{n} over AVOID_ENABLE {avoid_enable}");
        }
        assert_eq!(s.fc.reboots, 1, "PRX1_TYPE takes effect after a reboot");
        assert_eq!(s.result(G, "ados_profile")["rebooted"], json!(true));
    }
}

/// Runs `ados_profile` in a confined place on a copter matching the profile
/// but for `SRTL_ACCURACY` `have`; returns the `SRTL_ACCURACY` it leaves.
fn confined_srtl_accuracy_after_apply(have: f32) -> f32 {
    let mut p = ap_copter_params();
    let profile = crate::fc_profile::fc_profile(
        crate::fc_profile::Firmware::Ardupilot,
        ados_protocol::pilot::VehicleClass::Multirotor,
    );
    for row in profile {
        p.insert(row.name.into(), row.value);
    }
    p.insert("SRTL_ACCURACY".into(), have);
    let mut s = Sim::new(MavType::MAV_TYPE_QUADROTOR, p);
    s.fc.inputs.place_class = ados_protocol::pilot::PlaceClass::Confined;
    // One tick hands the engine the pilot's inputs.
    s.run(TICK);
    s.e.run_step(G, "ados_profile", s.now);
    s.wait_step("ados_profile", StepState::WaitingUser);
    s.act(G, "ados_profile", "apply", json!({}));
    s.until(|s| s.e.current_view().is_none(), 30_000);
    assert_eq!(s.step_state(G, "ados_profile"), StepState::Done);
    s.param("SRTL_ACCURACY")
}

#[test]
fn ados_profile_in_a_confined_place_keeps_a_tight_smartrtl_accuracy() {
    assert_eq!(confined_srtl_accuracy_after_apply(0.15), 0.15);
    // Coarser than the bound, the firmware default too: the bound is written.
    assert_eq!(
        confined_srtl_accuracy_after_apply(0.25),
        crate::fc_profile::CONFINED_SRTL_ACCURACY_MAX_M
    );
    assert_eq!(
        confined_srtl_accuracy_after_apply(2.0),
        crate::fc_profile::CONFINED_SRTL_ACCURACY_MAX_M
    );
}

#[test]
fn active_step_names_the_running_step() {
    let mut s = Sim::copter();
    assert_eq!(s.e.active_step(), None);
    assert_eq!(s.e.run_step(G, "accel", s.now)["ok"], json!(true));
    assert_eq!(s.e.active_step(), Some("accel"));
    do_accel(&mut s);
    s.until(|s| s.e.current_view().is_none(), 5_000);
    assert_eq!(s.e.active_step(), None);
}

#[test]
fn accel_pose_sequence() {
    let mut s = Sim::copter();
    assert_eq!(s.e.run_step(G, "accel", s.now)["ok"], json!(true));
    do_accel(&mut s);
    s.until(|s| s.e.current_view().is_none(), 5_000);
    assert_eq!(s.step_state(G, "accel"), StepState::Done);
    let poses: Vec<u8> = s
        .sent_cmds(MavCmd::MAV_CMD_ACCELCAL_VEHICLE_POS)
        .iter()
        .map(|p| p[0] as u8)
        .collect();
    assert_eq!(poses, vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(
        s.sent_cmds(MavCmd::MAV_CMD_PREFLIGHT_CALIBRATION)[0][4],
        1.0
    );
}

#[test]
fn compass_fitness_retry() {
    let mut s = Sim::copter();
    s.fc.script.mag_fitness = vec![30.0, 9.5].into();
    s.e.run_step(G, "compass", s.now);
    s.act(G, "compass", "start", json!({}));
    s.until(|s| s.e.current_view().is_none(), 30_000);
    assert_eq!(s.step_state(G, "compass"), StepState::Done);
    assert_eq!(s.sent_cmds(MavCmd::MAV_CMD_DO_START_MAG_CAL).len(), 2);
    let r = s.result(G, "compass");
    assert_eq!(r["attempts"], json!(2));
    assert_eq!(r["fitness_mgauss"]["0"], json!(9.5));
    // Three bad attempts fail the step.
    s.fc.script.mag_fitness = vec![40.0, 40.0, 40.0].into();
    s.e.run_step(G, "compass", s.now);
    s.act(G, "compass", "start", json!({}));
    s.until(|s| s.state() == Some(StepState::Failed), 30_000);
    assert_eq!(
        s.e.current_view().unwrap().blockers,
        vec!["setup.blocker.compass_fitness".to_string()]
    );
}

#[test]
fn plane_surface_reversal() {
    let mut s = Sim::new(MavType::MAV_TYPE_FIXED_WING, ap_plane_params());
    s.fc.custom_mode = 5;
    s.run(1100);
    s.e.run_step(G, "outputs", s.now);
    // Aileron (1), elevator (2), rudder (4); the elevator moves the wrong way.
    for ch in [1u8, 2, 4] {
        assert_eq!(s.e.current_view().unwrap().live["output_index"], json!(ch));
        s.act(G, "outputs", "test", json!({}));
        s.until(|s| s.state() == Some(StepState::WaitingUser), 5_000);
        s.act(
            G,
            "outputs",
            if ch == 2 { "answer_no" } else { "answer_yes" },
            json!({}),
        );
    }
    s.until(|s| s.e.current_view().is_none(), 5_000);
    assert_eq!(s.step_state(G, "outputs"), StepState::Done);
    assert_eq!(s.param("SERVO2_REVERSED"), 1.0);
    assert_eq!(s.param("SERVO1_REVERSED"), 0.0);
    assert_eq!(s.param("SERVO_AUTO_TRIM"), 1.0);
    // The surfaces were driven in MANUAL with a nose-up demand for the elevator.
    assert_eq!(s.sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE)[0][1], 0.0);
    assert!(s
        .fc
        .sent
        .iter()
        .any(|m| matches!(m, MavMessage::MANUAL_CONTROL(c) if c.x == -300 && c.y == 0)));
    assert!(s
        .fc
        .sent
        .iter()
        .any(|m| matches!(m, MavMessage::MANUAL_CONTROL(c) if c.y == 300)));
}

/// Ground done, battery full: the air wizard may run.
fn air_ready() -> Sim {
    let mut s = Sim::copter();
    s.e.state.ground.state = WizardState::Done;
    s.e.state.data.prop_in = Some(10.0);
    s.e.state.data.motor_kv = Some(900.0);
    s.e.state.data.cells = Some(4.0);
    confirm_area(&mut s);
    s
}

/// The operator confirmed the open area, wide enough for any class.
fn confirm_area(s: &mut Sim) {
    s.e.state.data.area = Some(AreaClear {
        radius_m: open_area_m(Class::Fixedwing),
        at: None,
    });
}

#[test]
fn air_wizard_needs_ground_and_battery() {
    let mut s = Sim::copter();
    assert_eq!(s.e.start(A, s.now)["err"], json!("ground_not_done"));
    let mut s2 = air_ready();
    s2.fc.battery_pct = 60;
    s2.run(1500);
    assert_eq!(
        s2.e.run_step(A, "first_hover", s2.now)["err"],
        json!("battery_low")
    );
    s.e.state.ground.state = WizardState::Done;
    assert_eq!(s.e.start(A, s.now)["ok"], json!(true));
    s.wait_step("preflight", StepState::WaitingUser);
    s.act(A, "preflight", "confirm_area", json!({}));
    s.wait_step("first_hover", StepState::WaitingUser);
    s.run(100);
    assert!(s.fc.effects.contains(&Effect::EnterTuning));
}

fn hover(s: &mut Sim) {
    assert_eq!(s.e.run_step(A, "first_hover", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "first_hover", "start", json!({}));
    s.until(|s| s.fc.alt > 2.9, 20_000);
    s.run(2000);
}

#[test]
fn first_hover_measures_and_lands() {
    let mut s = air_ready();
    hover(&mut s);
    s.until(|s| s.e.current_view().is_none(), 80_000);
    assert_eq!(s.step_state(A, "first_hover"), StepState::Done);
    let r = s.result(A, "first_hover");
    assert_eq!(r["vibration"], json!("pass"));
    assert_eq!(r["vibration_max"], json!([8.0, 9.0, 12.0]));
    assert!((r["hover_throttle"].as_f64().unwrap() - 0.35).abs() < 1e-6);
    assert!(!s.fc.armed);
    // Landed and disarmed: the tuning owner is handed back.
    assert!(s
        .fc
        .effects
        .contains(&Effect::ExitTuning { operator: false }));
}

fn abort_case(inject: impl Fn(&mut Sim), reason: &str, operator: bool) {
    let mut s = air_ready();
    hover(&mut s);
    let lands_before = s
        .sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE)
        .iter()
        .filter(|p| p[1] == 9.0)
        .count();
    inject(&mut s);
    s.until(|s| s.e.current_view().is_none(), 5_000);
    assert_eq!(s.step_state(A, "first_hover"), StepState::Failed);
    let v = s.e.view(s.now);
    let fh = v.wizards[1]
        .steps
        .iter()
        .find(|x| x.step == "first_hover")
        .unwrap();
    let _ = fh;
    let rec = &s.e.state.air.steps["first_hover"];
    assert_eq!(rec["state"], json!("failed"), "{reason}");
    let lands = s
        .sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE)
        .iter()
        .filter(|p| p[1] == 9.0)
        .count();
    if operator {
        // Sticks: the engine hands back. A pilot action already ended tuning.
        let exited =
            s.fc.effects
                .contains(&Effect::ExitTuning { operator: true });
        assert_eq!(exited, reason == "operator", "{reason}");
        assert_eq!(
            lands, lands_before,
            "operator takeover: the pilot holds, no landing"
        );
    } else {
        s.until(|s| !s.fc.armed, 30_000);
        let lands = s
            .sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE)
            .iter()
            .filter(|p| p[1] == 9.0)
            .count();
        assert!(
            lands > lands_before,
            "{reason}: abort lands; modes {:?}",
            s.sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE)
        );
        s.run(1500);
        assert!(
            s.fc.effects
                .contains(&Effect::ExitTuning { operator: false }),
            "{reason}"
        );
    }
}

#[test]
fn each_abort_trigger() {
    abort_case(|s| s.fc.battery_pct = 25, "battery", false);
    abort_case(|s| s.fc.wind = Some((90.0, 9.0)), "wind", false);
    abort_case(|s| s.fc.n = 25.0, "drift", false);
    abort_case(|s| s.fc.inputs.link_lost = true, "link_loss", false);
    abort_case(
        |s| s.fc.inputs.axes = [0.0, 0.6, 0.0, 0.0],
        "operator",
        true,
    );
    abort_case(|s| s.e.set_pilot_tuning(false), "operator_revoked", true);
}

#[test]
fn abort_blockers_name_the_trigger() {
    let mut s = air_ready();
    hover(&mut s);
    s.fc.battery_pct = 20;
    s.run(1500);
    let rec = &s.e.state.air.steps["first_hover"];
    assert_eq!(rec["state"], json!("failed"));
    assert_eq!(
        rec["blockers"],
        json!(["setup.blocker.aborted_battery"]),
        "the trigger is persisted"
    );
    let v = s.e.view(s.now);
    let fh = v
        .wizards
        .iter()
        .find(|w| w.id == A)
        .unwrap()
        .steps
        .iter()
        .find(|x| x.step == "first_hover")
        .unwrap();
    assert_eq!(
        fh.blockers,
        vec!["setup.blocker.aborted_battery".to_string()],
        "and listed after the run ended"
    );
    assert_eq!(
        s.e.wizard_state(A),
        WizardState::NotStarted,
        "a single-step run leaves the wizard state alone"
    );
}

#[test]
fn autotune_statustext_sequence_saves_gains() {
    let mut s = air_ready();
    assert_eq!(s.e.run_step(A, "autotune", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "autotune", "start", json!({}));
    s.until(
        |s| action_ids(s).contains(&"resume_yaw".to_string()),
        90_000,
    );
    // On a pack that is still good the second take-off is the operator's too.
    assert!(!s.fc.armed);
    assert_eq!(
        s.e.current_view().unwrap().body_key,
        "setup.autotune.body.yaw_ready"
    );
    s.act(A, "autotune", "resume_yaw", json!({}));
    s.until(|s| s.e.current_view().is_none(), 180_000);
    assert_eq!(
        s.step_state(A, "autotune"),
        StepState::Done,
        "{}",
        s.result(A, "autotune")
    );
    let r = s.result(A, "autotune");
    assert_eq!(r["copter_axes_saved"], json!(["roll", "pitch", "yaw"]));
    let changed: Vec<String> = serde_json::from_value(r["changed"].clone()).unwrap();
    for n in [
        "ATC_RAT_RLL_P",
        "ATC_ANG_RLL_P",
        "ATC_RAT_PIT_P",
        "ATC_RAT_YAW_P",
    ] {
        assert!(changed.contains(&n.to_string()), "{n} in {changed:?}");
    }
    assert!((s.param("AUTOTUNE_AGGR") - 0.075).abs() < 1e-6);
    // Roll + pitch first, then yaw and yaw D (4.6 firmware).
    assert_eq!(s.param("AUTOTUNE_AXES"), 12.0);
    let modes: Vec<f32> = s
        .sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE)
        .iter()
        .map(|p| p[1])
        .collect();
    assert_eq!(modes.iter().filter(|m| **m == 15.0).count(), 2, "{modes:?}");
    // Centred sticks during the tune, and never full down to land in AUTOTUNE.
    let sticks = |z: std::ops::Range<i16>| {
        s.fc.sent
            .iter()
            .filter(|m| matches!(m, MavMessage::MANUAL_CONTROL(c) if z.contains(&c.z)))
            .count()
    };
    assert!(sticks(500..501) > 0);
    assert!(sticks(200..400) > 0);
    assert_eq!(sticks(0..200), 0);
}

#[test]
fn autotune_yaw_waits_for_a_battery_swap() {
    let mut s = air_ready();
    s.e.run_step(A, "autotune", s.now);
    s.run(100);
    s.act(A, "autotune", "start", json!({}));
    // Battery sags below 50 % during roll/pitch.
    s.until(|s| s.fc.alt > 7.5, 20_000);
    s.fc.battery_pct = 45;
    s.until(
        |s| {
            s.e.current_view()
                .is_some_and(|v| v.actions.iter().any(|a| a.id == "resume_yaw"))
        },
        60_000,
    );
    assert!(s.e.data().autotune_yaw_pending);
    // "Tune yaw now" on the pack that flew roll and pitch is refused (it9: the
    // yaw round flew into the FC's battery failsafe).
    assert_eq!(
        s.e.action(A, "autotune", "resume_yaw", &Map::new(), s.now)["err"],
        json!("battery_low")
    );
    s.fc.battery_pct = 98;
    s.run(1100);
    s.act(A, "autotune", "resume_yaw", json!({}));
    s.until(|s| s.e.current_view().is_none(), 120_000);
    assert_eq!(
        s.result(A, "autotune")["copter_axes_saved"],
        json!(["roll", "pitch", "yaw"])
    );
    assert!(!s.e.data().autotune_yaw_pending);
}

#[test]
fn plane_doublets_stay_in_the_box() {
    // Point-mass plane at 18 m/s in a 3 m/s westerly (it8: the skywalker
    // left the 400 m box downwind in 20 s), entering heading east, with a
    // sluggish bank (1 s lag, at most 35°) and a 1.5 m/s sink at neutral
    // pitch, as ArduPlane's FBWA-like AUTOTUNE flies at a fixed throttle.
    let box_m = 400.0;
    let mut d = Doublets::new(0, 45.0, 20.0, box_m);
    let (mut n, mut e, mut hdg, mut h) = (48.0f32, -47.0f32, 1.5f32, 80.0f32);
    let v = 18.0;
    let mut bank = 0.0f32;
    let (mut max_d, mut h_lo, mut h_hi) = (0.0f32, f32::MAX, f32::MIN);
    let mut t = 0;
    let mut saw = (false, false);
    while t < 240_000 {
        let dm = d.demand(t, [n, e], hdg, 80.0 - h);
        saw.0 |= dm.roll.abs() > 0.9;
        saw.1 |= dm.pitch.abs() > 0.5;
        let target = (dm.roll * 45f32).clamp(-35.0, 35.0).to_radians();
        bank += (target - bank) * 0.02;
        hdg += 9.81 * bank.tan() / v * 0.02;
        n += v * hdg.cos() * 0.02;
        e += (v * hdg.sin() + 3.0) * 0.02;
        h += (v * (dm.pitch * 20f32).to_radians().sin() - 1.5) * 0.02;
        max_d = max_d.max((n * n + e * e).sqrt());
        h_lo = h_lo.min(h);
        h_hi = h_hi.max(h);
        t += 20;
    }
    assert!(max_d < 0.8 * box_m, "left the inner tuning box: {max_d}");
    assert!(
        h_lo > 50.0 && h_hi < 110.0,
        "height {h_lo}..{h_hi} m around the 80 m loiter"
    );
    assert!(saw.0 && saw.1, "both doublet axes flown");
}

/// The item names the step that settles it: the first unfinished ground step
/// after detection, or the calibration a PreArm text asks for. A PreArm text
/// holds between ArduPilot's 30 s repeats.
#[test]
fn setup_needed_from_prearm_text() {
    let need = |msg: &str, step: &str| {
        Some(super::SetupNeed {
            msg: msg.into(),
            step: step.into(),
        })
    };
    let mut s = Sim::copter();
    assert_eq!(
        s.e.setup_needed(s.now),
        need("Aircraft setup not completed", "frame")
    );
    s.e.state
        .ground
        .steps
        .insert("frame".into(), json!({"state": "done"}));
    assert_eq!(
        s.e.setup_needed(s.now),
        need("Aircraft setup not completed", "accel")
    );
    s.e.state.ground.state = WizardState::Done;
    assert_eq!(s.e.setup_needed(s.now), None);
    let m = MavMessage::STATUSTEXT(ados_protocol::mavlink::ardupilotmega::STATUSTEXT_DATA {
        text: "PreArm: Compass not calibrated".into(),
        ..Default::default()
    });
    s.e.on_fc(1, 1, &m, s.now);
    assert_eq!(
        s.e.setup_needed(s.now + 31_000),
        need("Compass not calibrated", "compass")
    );
    assert_eq!(s.e.setup_needed(s.now + 36_000), None);
}

#[test]
fn stream_frames_and_list_shape() {
    let mut s = Sim::copter();
    s.e.start(G, s.now);
    let frames = s.e.frames(s.now);
    let v: Vec<Value> = frames
        .iter()
        .map(|f| serde_json::to_value(f).unwrap())
        .collect();
    assert!(v
        .iter()
        .any(|f| f["kind"] == json!("wizard") && f["data"]["id"] == json!("ground")));
    assert!(v
        .iter()
        .any(|f| f["kind"] == json!("step") && f["data"]["step"] == json!("detect")));
    let list = s.e.request("setup.list", &json!({}), s.now);
    for k in [
        "v",
        "uid",
        "firmware",
        "firmware_version",
        "vehicle_class",
        "running",
        "wizards",
        "report",
    ] {
        assert!(list.get(k).is_some(), "{k}");
    }
    assert_eq!(list["uid"], json!("00c0ffee12345678"));
    assert_eq!(list["running"]["step"], json!("detect"));
    let step = &list["wizards"][0]["steps"][0];
    for k in [
        "wizard",
        "step",
        "title_key",
        "body_key",
        "args",
        "image",
        "state",
        "progress",
        "live",
        "actions",
        "blockers",
        "result",
    ] {
        assert!(step.get(k).is_some(), "{k}");
    }
    assert_eq!(step["title_key"], json!("setup.detect.title"));
    // A second wizard cannot start while one runs.
    assert_eq!(
        s.e.request("setup.start", &json!({"wizard": "ground"}), s.now)["err"],
        json!("wizard_running")
    );
    assert_eq!(
        s.e.request("setup.abort", &json!({"wizard": "ground"}), s.now)["ok"],
        json!(true)
    );
    assert_eq!(s.e.wizard_state(G), WizardState::Aborted);
}

#[test]
fn question_and_body_args_fill_every_placeholder() {
    // Motors: each question names the motor number on the layout image.
    let mut s = Sim::copter();
    s.e.run_step(G, "outputs", s.now);
    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(s.e.current_view().unwrap().args["n"].clone());
        s.act(G, "outputs", "test", json!({}));
        s.until(
            |s| {
                s.e.current_view().unwrap().live.get("question_key")
                    == Some(&json!("setup.question.motor_position"))
            },
            5_000,
        );
        s.check_placeholders();
        s.act(G, "outputs", "answer_yes", json!({}));
        s.check_placeholders();
        s.act(G, "outputs", "answer_yes", json!({}));
    }
    // Quad X in test order A..D is motors 1, 4, 2, 3.
    assert_eq!(seen, vec![json!(1), json!(4), json!(2), json!(3)]);
    // Plane level: "nose up about {deg}°".
    let mut p = Sim::new(MavType::MAV_TYPE_FIXED_WING, ap_plane_params());
    p.e.run_step(G, "level", p.now);
    p.check_placeholders();
    assert_eq!(p.e.current_view().unwrap().args["deg"], json!(3.0));
    // Preflight with a low battery: "nothing within {radius} m", "below {pct} %".
    let mut a = Sim::copter();
    a.e.state.ground.state = WizardState::Done;
    a.fc.battery_pct = 60;
    a.run(1500);
    assert_eq!(a.e.start(A, a.now)["ok"], json!(true));
    a.run(200);
    let v = a.e.current_view().unwrap();
    assert!(
        v.blockers
            .contains(&"setup.blocker.battery_low".to_string()),
        "{:?}",
        v.blockers
    );
    a.check_placeholders();
    assert_eq!(v.args["radius"], json!(30));
    assert_eq!(v.args["pct"], json!(80));
}

/// Boot a fake FC against an engine on `dir` until the engine files its state
/// under an identity; returns the `GET /api/v1/fc-setup` view.
fn boot(
    dir: &std::path::Path,
    mav_type: MavType,
    uid: u64,
    uid2: Option<[u8; 18]>,
) -> super::schema::SetupView {
    let params = if mav_type == MavType::MAV_TYPE_FIXED_WING {
        ap_plane_params()
    } else {
        ap_copter_params()
    };
    let mut e = Engine::new(dir, 0);
    let mut fc = FakeFc::new(mav_type, params);
    fc.uid = uid;
    fc.uid2 = uid2;
    let mut t = 0;
    while e.uid.is_none() {
        assert!(t < 10_000, "no identity adopted");
        t += TICK;
        fc.step(&mut e, t);
    }
    e.view(t)
}

#[test]
fn identity_from_uid_then_uid2_then_derived() {
    use super::fcstate::IdSource;
    let dir = tempfile::tempdir().unwrap();
    // A board with a 64-bit uid.
    let v = boot(
        dir.path(),
        MavType::MAV_TYPE_QUADROTOR,
        0x00C0_FFEE_1234_5678,
        None,
    );
    assert_eq!(
        (v.uid.as_deref(), v.uid_source),
        (Some("00c0ffee12345678"), Some(IdSource::Uid))
    );
    // uid 0 with a uid2 (the MAVLink 2 extension, read from the raw frame).
    let mut u2 = [0u8; 18];
    u2[..12].copy_from_slice(&[
        0x30, 0x00, 0x28, 0x00, 0x0b, 0x51, 0x33, 0x30, 0x38, 0x38, 0x36, 0x37,
    ]);
    let v = boot(dir.path(), MavType::MAV_TYPE_QUADROTOR, 0, Some(u2));
    assert_eq!(v.uid_source, Some(IdSource::Uid2));
    assert_eq!(
        v.uid.as_deref(),
        Some("300028000b51333038383637000000000000")
    );
    // uid2 supersedes a non-zero uid.
    let v = boot(dir.path(), MavType::MAV_TYPE_QUADROTOR, 7, Some(u2));
    assert_eq!(v.uid_source, Some(IdSource::Uid2));
    // Neither (SITL): a derived id, stable across a reboot, different per vehicle type.
    let a = boot(dir.path(), MavType::MAV_TYPE_QUADROTOR, 0, None);
    assert_eq!(a.uid_source, Some(IdSource::Derived));
    let id = a.uid.clone().unwrap();
    assert!(id.starts_with('d') && id.len() == 17, "{id}");
    let again = boot(dir.path(), MavType::MAV_TYPE_QUADROTOR, 0, Some([0; 18]));
    assert_eq!(
        again.uid.as_deref(),
        Some(id.as_str()),
        "an all-zero uid2 counts as none"
    );
    let plane = boot(dir.path(), MavType::MAV_TYPE_FIXED_WING, 0, None);
    assert_ne!(plane.uid, a.uid);
    // The wizard starts on a derived id, and its state persists under it.
    let mut e = Engine::new(dir.path(), 0);
    let mut fc = FakeFc::new(MavType::MAV_TYPE_QUADROTOR, ap_copter_params());
    fc.uid = 0;
    let mut t = 0;
    while e.uid.is_none() || !e.params.complete() {
        t += TICK;
        fc.step(&mut e, t);
    }
    assert_eq!(e.start(G, t)["ok"], json!(true));
    let state = std::fs::read_to_string(dir.path().join(&id).join("state.json")).unwrap();
    assert!(state.contains("\"uid_source\": \"derived\""), "{state}");
    assert!(state.contains("\"state\": \"running\""), "{state}");
}

#[test]
fn uid2_parses_from_trimmed_and_full_frames() {
    use super::fcstate::uid2_from_frame;
    let mut payload = vec![0u8; 78];
    payload[60] = 0xAB;
    payload[77] = 0xCD;
    let mut f = vec![0xFD, 78, 0, 0, 0, 1, 1, 148, 0, 0];
    f.extend_from_slice(&payload);
    f.extend_from_slice(&[0, 0]);
    let u = uid2_from_frame(&f).unwrap();
    assert_eq!((u[0], u[17]), (0xAB, 0xCD));
    // Trimmed to the fixed fields (no extension sent): all zero.
    let mut g = vec![0xFD, 60, 0, 0, 0, 1, 1, 148, 0, 0];
    g.extend_from_slice(&[1u8; 60]);
    assert_eq!(uid2_from_frame(&g), Some([0u8; 18]));
    // MAVLink 1 or another message: nothing.
    assert_eq!(uid2_from_frame(&[0xFE, 60, 0, 1, 1, 148]), None);
    let mut h = f.clone();
    h[7] = 0;
    assert_eq!(uid2_from_frame(&h), None);
}

fn plane_with_airspeed() -> Sim {
    let mut p = ap_plane_params();
    p.insert("ARSPD_TYPE".into(), 100.0);
    let mut s = Sim::new(MavType::MAV_TYPE_FIXED_WING, p);
    s.run(1100);
    s
}

fn action_ids(s: &Sim) -> Vec<String> {
    s.e.current_view()
        .map(|v| v.actions.iter().map(|a| a.id.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn airspeed_cal_runs_with_the_ground_pressure_command() {
    // ArduPilot zeroes the airspeed sensor in PREFLIGHT_CALIBRATION p3 = 1
    // (IN_PROGRESS, then ACCEPTED); p6 = 2 is UNSUPPORTED there.
    let mut s = plane_with_airspeed();
    assert_eq!(s.e.run_step(G, "airspeed", s.now)["ok"], json!(true));
    s.wait_step("airspeed", StepState::WaitingUser);
    s.act(G, "airspeed", "start", json!({}));
    s.until(|s| s.e.current_view().is_none(), 10_000);
    assert_eq!(s.step_state(G, "airspeed"), StepState::Done);
    let sent = s.sent_cmds(MavCmd::MAV_CMD_PREFLIGHT_CALIBRATION);
    assert_eq!(sent.last().map(|p| (p[2], p[5])), Some((1.0, 0.0)));
}

#[test]
fn airspeed_skipped_when_the_fc_reports_no_sensor() {
    let mut s = plane_with_airspeed();
    s.fc.script.sensors_present =
        Some(ados_protocol::mavlink::ardupilotmega::MavSysStatusSensor::empty());
    s.run(1100);
    s.e.run_step(G, "airspeed", s.now);
    s.until(|s| s.e.current_view().is_none(), 1_000);
    assert_eq!(s.step_state(G, "airspeed"), StepState::Skipped);
    assert_eq!(
        s.result(G, "airspeed")["reason"],
        json!("no_airspeed_sensor")
    );
}

#[test]
fn failed_optional_step_offers_retry_and_skip() {
    let mut s = plane_with_airspeed();
    s.fc.script.airspeed_cal_ok = false;
    s.e.run_step(G, "airspeed", s.now);
    s.wait_step("airspeed", StepState::WaitingUser);
    s.act(G, "airspeed", "start", json!({}));
    s.wait_step("airspeed", StepState::Failed);
    assert_eq!(
        s.e.current_view().unwrap().blockers,
        vec!["setup.blocker.calibration_failed".to_string()]
    );
    assert_eq!(action_ids(&s), ["retry", "skip"]);
    let skip =
        s.e.current_view()
            .unwrap()
            .actions
            .into_iter()
            .find(|a| a.id == "skip")
            .unwrap();
    assert_eq!(
        (skip.style, skip.confirm),
        (
            super::schema::ActionStyle::Secondary,
            super::schema::Confirm::None
        )
    );
    // Retry: back to the step's first screen, which still offers skip.
    s.act(G, "airspeed", "retry", json!({}));
    assert_eq!(s.state(), Some(StepState::WaitingUser));
    assert_eq!(action_ids(&s), ["start", "skip"]);
    s.act(G, "airspeed", "start", json!({}));
    s.wait_step("airspeed", StepState::Failed);
    s.act(G, "airspeed", "skip", json!({}));
    s.until(|s| s.e.current_view().is_none(), 1_000);
    assert_eq!(s.step_state(G, "airspeed"), StepState::Skipped);
    // A required step offers retry only, and retry is refused before a failure.
    let mut c = Sim::copter();
    c.e.run_step(G, "frame", c.now);
    assert_eq!(
        c.e.action(G, "frame", "retry", &Map::new(), c.now)["err"],
        json!("not_failed")
    );
}

fn ritz_params() -> std::collections::BTreeMap<String, f32> {
    let mut p = ap_plane_params();
    for (k, v) in [
        ("Q_ENABLE", 1.0),
        ("Q_TAILSIT_ENABLE", 1.0),
        ("Q_FRAME_CLASS", 10.0),
        ("Q_FRAME_TYPE", 1.0),
        ("SERVO1_FUNCTION", 77.0),
        ("SERVO2_FUNCTION", 78.0),
        ("SERVO3_FUNCTION", 73.0),
        ("SERVO4_FUNCTION", 74.0),
        ("SERVO5_FUNCTION", 75.0),
        ("SERVO6_FUNCTION", 76.0),
        ("SERVO2_REVERSED", 0.0),
    ] {
        p.insert(k.to_string(), v);
    }
    p
}

#[test]
fn tailsitter_frame_keeps_its_class_and_outputs() {
    let mut s = Sim::new(MavType::MAV_TYPE_VTOL_TAILSITTER_DUOROTOR, ritz_params());
    s.e.run_step(G, "frame", s.now);
    let inputs = s.e.current_view().unwrap().args["inputs"].clone();
    assert_eq!(inputs["frame_class"]["value"], json!(10.0));
    assert!(inputs["frame_class"]["options"]
        .as_array()
        .unwrap()
        .contains(&json!(10)));
    assert!(
        inputs.get("wing").is_none(),
        "a tailsitter's outputs belong to its mixer"
    );
    s.act(
        G,
        "frame",
        "apply",
        json!({"frame_class": 10, "frame_type": 1, "prop_in": 9, "motor_kv": 1000, "cells": 4}),
    );
    s.until(|s| s.e.current_view().is_none(), 10_000);
    assert_eq!(s.step_state(G, "frame"), StepState::Done);
    assert_eq!(s.fc.reboots, 0, "nothing changed, nothing to reboot for");
    assert_eq!(
        (s.param("Q_FRAME_CLASS"), s.param("SERVO3_FUNCTION")),
        (10.0, 73.0)
    );

    // Outputs: both elevons, then the right and left throttles (test order 1 and 3), position only.
    s.e.run_step(G, "outputs", s.now);
    let mut questions = 0;
    while s.e.current_view().is_some() {
        s.until(
            |s| s.state() == Some(StepState::WaitingUser) || s.e.current_view().is_none(),
            10_000,
        );
        let ids = action_ids(&s);
        if ids.iter().any(|a| a == "test") {
            s.act(G, "outputs", "test", json!({}));
        } else if ids.iter().any(|a| a == "answer_yes") {
            questions += 1;
            s.act(G, "outputs", "answer_yes", json!({}));
        } else if s.e.current_view().is_some() {
            panic!("outputs waits with {ids:?}");
        }
    }
    assert_eq!(s.step_state(G, "outputs"), StepState::Done);
    assert_eq!(
        questions, 4,
        "two surfaces, two motors without a direction question"
    );
    let seqs: Vec<f32> = s
        .sent_cmds(MavCmd::MAV_CMD_DO_MOTOR_TEST)
        .iter()
        .map(|p| p[0])
        .collect();
    assert_eq!(seqs, [1.0, 3.0]);
}

#[test]
fn plane_frame_defaults_to_the_wing_its_outputs_describe() {
    let mut p = ap_plane_params();
    p.insert("SERVO1_FUNCTION".into(), 78.0);
    p.insert("SERVO2_FUNCTION".into(), 77.0);
    let mut s = Sim::new(MavType::MAV_TYPE_FIXED_WING, p);
    s.e.run_step(G, "frame", s.now);
    assert_eq!(
        s.e.current_view().unwrap().args["inputs"]["wing"]["value"],
        json!("elevon")
    );
    s.act(G, "frame", "apply", json!({"wing": "elevon", "cells": 4}));
    s.until(|s| s.e.current_view().is_none(), 10_000);
    // Confirming the wing the outputs already describe keeps their assignment.
    assert_eq!(
        (s.param("SERVO1_FUNCTION"), s.param("SERVO2_FUNCTION")),
        (78.0, 77.0)
    );
}

#[test]
fn frame_reboot_that_never_returns_fails_with_timeout() {
    let mut s = Sim::copter();
    s.fc.script.reboot_returns = false;
    s.e.run_step(G, "frame", s.now);
    s.act(
        G,
        "frame",
        "apply",
        json!({"frame_class": 2, "frame_type": 1, "prop_in": 10, "motor_kv": 900, "cells": 4}),
    );
    s.until(|s| s.state() == Some(StepState::Failed), 130_000);
    let v = s.e.current_view().unwrap();
    assert_eq!(v.blockers, vec!["setup.blocker.timeout".to_string()]);
    assert_eq!(action_ids(&s), ["retry"], "frame is required: no skip");
    // The FC is gone: retry returns to the first screen, but nothing that
    // drives the FC "completes" against the cached parameters.
    s.act(G, "frame", "retry", json!({}));
    let args: Map<String, Value> =
        json!({"frame_class": 2, "frame_type": 1, "prop_in": 10, "motor_kv": 900, "cells": 4})
            .as_object()
            .cloned()
            .unwrap();
    assert_eq!(
        s.e.action(G, "frame", "apply", &args, s.now)["err"],
        json!("no_fc")
    );
}

/// Answer the waiting step the way the bench driver does, retrying while
/// the engine is still taking `tuning`.
fn answer(s: &mut Sim, w: WizardId) {
    let Some(v) = s.e.current_view() else { return };
    if v.state != StepState::WaitingUser {
        return;
    }
    let ids: Vec<String> = v.actions.iter().map(|a| a.id.clone()).collect();
    let Some(a) = ["confirm_area", "apply", "start", "resume_yaw", "start_wing"]
        .iter()
        .find(|a| ids.iter().any(|i| i == *a))
    else {
        panic!("{} waits with {ids:?}", v.step);
    };
    let r = s.e.action(w, &v.step, a, &Map::new(), s.now);
    assert!(
        r["ok"] == json!(true) || r["err"] == json!("tuning_pending"),
        "{}/{a}: {r}",
        v.step
    );
}

/// Drive the air wizard until `cond`, answering every waiting step.
fn drive_air(s: &mut Sim, cond: impl Fn(&Sim) -> bool, max_ms: u64) {
    let end = s.now + max_ms;
    while !cond(s) {
        assert!(
            s.now < end && s.e.wizard_state(A) == WizardState::Running,
            "air wizard {:?} at {:?}; air steps {:?}",
            s.e.wizard_state(A),
            s.e.current_view().map(|v| (v.step, v.state, v.blockers)),
            s.e.state.air.steps
        );
        answer(s, A);
        s.run(100);
    }
}

#[test]
fn air_wizard_flies_first_hover_then_autotune() {
    // first_hover lands and disarms; autotune arms again under the same
    // `tuning` owner and runs (no operator-takeover abort).
    let mut s = air_ready();
    assert_eq!(s.e.start(A, s.now)["ok"], json!(true));
    drive_air(
        &mut s,
        |s| s.step_id().as_deref() == Some("autotune"),
        150_000,
    );
    assert_eq!(s.step_state(A, "first_hover"), StepState::Done);
    drive_air(&mut s, |s| s.fc.armed && s.fc.alt > 5.0, 30_000);
    // ArduCopter only enters AUTOTUNE from a hold mode (LOITER here), not GUIDED.
    drive_air(&mut s, |s| s.fc.custom_mode == 15, 20_000);
    let modes: Vec<f32> = s
        .sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE)
        .iter()
        .map(|p| p[1])
        .collect();
    let at = modes.iter().position(|m| *m == 15.0).unwrap();
    assert_eq!(
        modes[..at].last(),
        Some(&5.0),
        "LOITER before AUTOTUNE: {modes:?}"
    );
    s.run(3000);
    assert_eq!(
        s.e.wizard_state(A),
        WizardState::Running,
        "{:?}",
        s.e.state.air.steps.get("autotune")
    );
    assert_eq!(s.step_id().as_deref(), Some("autotune"));
}

#[test]
fn refused_autotune_mode_fails_fast_and_lands() {
    let mut s = air_ready();
    s.fc.script.refuse_autotune = true;
    assert_eq!(s.e.run_step(A, "autotune", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "autotune", "start", json!({}));
    s.until(|s| s.state() == Some(StepState::Failed), 60_000);
    assert_eq!(
        s.e.current_view().unwrap().blockers,
        vec!["setup.blocker.tuning_refused".to_string()]
    );
    s.until(|s| !s.fc.armed, 30_000);
}

#[test]
fn autotune_stops_when_the_fc_leaves_the_tune_mode() {
    // A failsafe takes the FC out of AUTOTUNE: the wizard ends, hands the aircraft
    // back and sends no mode over the FC's.
    let mut s = air_ready();
    s.fc.script.autotune_s = 600;
    assert_eq!(s.e.run_step(A, "autotune", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "autotune", "start", json!({}));
    s.until(|s| s.fc.custom_mode == 15, 30_000);
    s.run(2000);
    let sent = s.sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE).len();
    s.fc.custom_mode = 6; // RTL
    s.until(|s| s.e.current_view().is_none(), 5_000);
    assert_eq!(
        s.e.state.air.steps["autotune"]["blockers"],
        json!(["setup.blocker.aborted_fc_failsafe"])
    );
    assert!(s
        .fc
        .effects
        .contains(&Effect::ExitTuning { operator: false }));
    s.run(10_000);
    assert_eq!(s.fc.custom_mode, 6, "the FC keeps its own mode");
    assert_eq!(
        s.sent_cmds(MavCmd::MAV_CMD_DO_SET_MODE).len(),
        sent,
        "no mode forced over the FC"
    );
}

#[test]
fn plane_tecs_stays_above_its_floor_and_autotune_reaches_the_loiter() {
    let mut p = ap_plane_params();
    for (k, v) in [
        ("THR_MAX", 100.0),
        ("TKOFF_ALT", 50.0),
        ("TRIM_THROTTLE", 45.0),
        ("AIRSPEED_MIN", 12.0),
        ("AIRSPEED_MAX", 25.0),
        ("AIRSPEED_CRUISE", 18.0),
        ("TECS_CLMB_MAX", 5.0),
        ("TECS_SINK_MAX", 5.0),
        ("TECS_SINK_MIN", 2.0),
        ("SERVO1_TRIM", 1500.0),
        ("SERVO2_TRIM", 1500.0),
        ("SERVO4_TRIM", 1500.0),
    ] {
        p.insert(k.into(), v);
    }
    let mut s = Sim::new(MavType::MAV_TYPE_FIXED_WING, p);
    s.e.state.ground.state = WizardState::Done;
    assert_eq!(s.e.start(A, s.now)["ok"], json!(true));
    drive_air(
        &mut s,
        |s| s.step_id().as_deref() == Some("tecs_measure") && s.state() == Some(StepState::Running),
        600_000,
    );
    // The sink stages end at the 50 m floor; the idle dive is not carried on below it.
    let mut min_alt = f32::MAX;
    while s.step_id().as_deref() == Some("tecs_measure") {
        assert!(
            s.e.wizard_state(A) == WizardState::Running,
            "{:?}",
            s.e.state.air.steps
        );
        answer(&mut s, A);
        s.run(100);
        min_alt = min_alt.min(s.fc.alt);
    }
    assert!(min_alt > 40.0, "tecs_measure sank to {min_alt} m");
    // The TECS stages left an offboard GUIDED height; the autotune loiter overrides it.
    drive_air(&mut s, |s| s.fc.custom_mode == 8, 90_000);
    assert!(s.fc.alt > 70.0, "autotune at {} m", s.fc.alt);
}

#[test]
fn vtol_first_hover_climbs_to_the_transition_height() {
    // ArduPlane ignores local position setpoints (the fake does too): after the 45 s
    // hover the tailsitter must climb through its GUIDED target height (it10 held 3 m
    // for 650 s waiting for a climb that local setpoints never started).
    let mut p = ritz_params();
    p.insert("Q_GUIDED_MODE".into(), 1.0);
    let mut s = Sim::new(MavType::MAV_TYPE_VTOL_TAILSITTER_DUOROTOR, p);
    s.e.state.ground.state = WizardState::Done;
    confirm_area(&mut s);
    // A box kept from an earlier session, far away: this run starts its own.
    s.e.state.data.box_center = Some([500.0, 500.0]);
    s.e.state.data.box_latlon = Some((474_100_000, 85_100_000));
    assert_eq!(s.e.run_step(A, "first_hover", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "first_hover", "start", json!({}));
    s.until(|s| s.fc.alt > 2.9, 20_000);
    assert_eq!(
        s.e.state.data.box_center,
        Some([0.0, 0.0]),
        "the box is this take-off's"
    );
    // The box centre was fixed before the GPS settled, 9 m off (it11: "VTOL Position1 d=8.0"):
    // the climb holds the current position rather than flying the tailsitter there.
    s.e.state.data.box_latlon = Some((474_000_800, 85_000_000));
    s.until(|s| s.fc.alt > 28.0, 75_000);
    let climb_at = s.fc.sent.iter().rev().find_map(|m| match m {
        MavMessage::COMMAND_INT(c) if c.command == MavCmd::MAV_CMD_DO_REPOSITION => Some(c.x),
        _ => None,
    });
    assert_eq!(climb_at, Some(474_000_000), "climb in place");
    // Forward flight: the tailsitter circles the plane's box, not the hover's 20 m.
    s.fc.vtol_fw = true;
    s.fc.n = 150.0;
    s.run(3000);
    assert_eq!(
        s.step_id().as_deref(),
        Some("first_hover"),
        "{:?}",
        s.e.state.air.steps
    );
    assert_eq!(
        s.state(),
        Some(StepState::Running),
        "no drift abort in forward flight"
    );
}

#[test]
fn vtol_first_hover_hovers_in_place_then_flies_the_transition() {
    // A tuning box another run left in the aircraft record (8 m south: on the bench every
    // SITL airframe shares one uid) drew the tailsitter's climb toward it, and the
    // transition's fixed-wing loiter tripped the 20 m copter drift box 2 s after
    // "Transition FW done".
    let mut p = ritz_params();
    p.insert("Q_GUIDED_MODE".into(), 1.0);
    p.insert("Q_M_THST_HOVER".into(), 0.3);
    let mut s = Sim::new(MavType::MAV_TYPE_VTOL_TAILSITTER_DUOROTOR, p);
    s.e.state.ground.state = WizardState::Done;
    confirm_area(&mut s);
    s.e.state.data.box_center = Some([-8.0, 0.0]);
    s.e.state.data.box_latlon = Some((474_000_000 - 719, 85_000_000));
    assert_eq!(s.e.run_step(A, "first_hover", s.now)["ok"], json!(true));
    s.run(100);
    s.act(A, "first_hover", "start", json!({}));
    s.until(|s| s.fc.alt > 2.9, 20_000);
    let end = s.now + 90_000;
    let mut off = 0.0f32;
    while s.fc.alt < 27.0 {
        assert!(
            s.now < end && s.state() == Some(StepState::Running),
            "climb: {:?} at {} m",
            s.e.state.air.steps,
            s.fc.alt
        );
        s.run(100);
        off = off.max(s.fc.n.hypot(s.fc.e));
    }
    assert!(
        off < 1.0,
        "left the take-off point by {off} m while hovering and climbing"
    );
    s.until(|s| s.e.current_view().is_none(), 200_000);
    assert_eq!(
        s.step_state(A, "first_hover"),
        StepState::Done,
        "{:?}",
        s.e.state.air.steps
    );
    let r = s.result(A, "first_hover");
    assert_eq!(r["transition_fw"], json!(true));
    assert_eq!(r["transition_mc"], json!(true));
    assert!(!s.fc.armed);
}

#[test]
fn tuning_box_is_not_persisted() {
    let mut st = super::store::AircraftState::default();
    st.data.box_center = Some([3.0, 4.0]);
    st.data.box_latlon = Some((1, 2));
    st.data.hover_throttle = Some(0.3);
    let back: super::store::AircraftState =
        serde_json::from_slice(&serde_json::to_vec(&st).unwrap()).unwrap();
    assert_eq!((back.data.box_center, back.data.box_latlon), (None, None));
    assert_eq!(back.data.hover_throttle, Some(0.3));
}

#[test]
fn vtol_air_wizard_flies_every_step() {
    // The tailsitter's whole air wizard: hover, transitions, the fixed-wing steps, QAUTOTUNE
    // and the wing's AUTOTUNE, verify. Every VTOL step after the first transition hovers
    // somewhere on the fixed-wing loiter, so none may abort on the hover's 20 m box.
    let mut p = ritz_params();
    for (k, v) in [
        ("Q_GUIDED_MODE", 1.0),
        ("Q_M_THST_HOVER", 0.3),
        ("THR_MAX", 100.0),
        ("TRIM_THROTTLE", 45.0),
        ("AIRSPEED_MIN", 12.0),
        ("AIRSPEED_MAX", 25.0),
        ("AIRSPEED_CRUISE", 18.0),
        ("TECS_CLMB_MAX", 5.0),
        ("TECS_SINK_MAX", 5.0),
        ("TECS_SINK_MIN", 2.0),
        ("SERVO1_TRIM", 1500.0),
        ("SERVO2_TRIM", 1500.0),
        ("Q_AUTOTUNE_AXES", 7.0),
        ("Q_AUTOTUNE_AGGR", 0.1),
        ("Q_A_ANG_RLL_P", 4.5),
        ("Q_A_ANG_PIT_P", 4.5),
        ("Q_A_RAT_RLL_P", 0.25),
        ("Q_A_RAT_PIT_P", 0.25),
        ("Q_A_RAT_YAW_P", 0.2),
        ("AUTOTUNE_LEVEL", 6.0),
    ] {
        p.insert(k.into(), v);
    }
    let mut s = Sim::new(MavType::MAV_TYPE_VTOL_TAILSITTER_DUOROTOR, p);
    s.e.state.ground.state = WizardState::Done;
    // The preflight asks for the wing's circle, not a hover's.
    assert_eq!(open_area_m(Class::Vtol), 400);
    assert_eq!(s.e.start(A, s.now)["ok"], json!(true));
    drive_air(
        &mut s,
        |s| s.e.wizard_state(A) == WizardState::Done,
        1_200_000,
    );
    for (id, rec) in &s.e.state.air.steps {
        assert!(
            matches!(rec["state"].as_str(), Some("done" | "skipped")),
            "{id}: {rec}"
        );
    }
    assert!(s.result(A, "autotune")["changed"]
        .as_array()
        .unwrap()
        .contains(&json!("Q_A_ANG_RLL_P")));
    assert_eq!(s.result(A, "first_hover")["transition_mc"], json!(true));
    assert!(!s.fc.armed);
}

mod no_rc;
mod outputs;
mod put_back;
mod safety;

mod liftoff;

mod airframe;

mod measured;
mod resume;
mod return_height;
mod revert;
mod takeoff_gate;
mod tune;
