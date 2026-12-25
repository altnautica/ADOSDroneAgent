//! Fixed-wing air steps: `first_flight`, `trim_air`, `airspeed_cal` and
//! `tecs_measure`. They chain in the air: each starts from a GUIDED loiter
//! over the tuning box and ends in one. A VTOL takes off vertically and
//! transitions to forward flight first.

mod to_loiter;

use serde_json::{json, Map, Value};

use crate::setup::adapters::{ardupilot_plane, Mode};
use crate::setup::fcstate::Class;
use crate::setup::flight::{self, height, plane_loiter, Hop, PLANE_LOITER_ALT_M};
use crate::setup::measure::{request_streams, Acc};
use crate::setup::schema::{obj, Action};
use crate::setup::step::{writes_settled, ActErr, Cx, Step, StepCore};

pub use to_loiter::ToLoiter;

/// First-flight loiter time.
pub const FIRST_FLIGHT_MS: u64 = 60_000;
pub const TRIM_MS: u64 = 30_000;
pub const AIRSPEED_CAL_MS: u64 = 120_000;
/// TECS measurement window per phase.
pub const TECS_PHASE_MS: u64 = 15_000;
/// Settle time before sampling a TECS phase.
const TECS_SETTLE_MS: u64 = 3000;
/// A TECS descent stops at this height.
const TECS_FLOOR_M: f32 = 50.0;
/// Measured TECS limits are scaled by this.
pub const TECS_MARGIN: f32 = 0.8;
/// What the TECS stages measure, in order.
const TECS_LIMITS: [&str; 3] = ["TECS_CLMB_MAX", "TECS_SINK_MIN", "TECS_SINK_MAX"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    FirstFlight,
    TrimAir,
    AirspeedCal,
    TecsMeasure,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Idle,
    Positioning,
    Measuring { since: u64 },
    Tecs { stage: u8, since: u64 },
    ReadBack,
}

pub struct PlaneAir {
    core: StepCore,
    kind: Kind,
    to: ToLoiter,
    phase: Phase,
    acc: Acc,
    result: Map<String, Value>,
    /// TECS stage samples (m/s, positive up).
    climb: Vec<f32>,
    /// Parameters a TECS stage raised for itself: always put back.
    raised: Vec<&'static str>,
    /// Parameters the step set or measured: kept when it completes, put back
    /// when it stops short.
    measured: Vec<&'static str>,
}

impl PlaneAir {
    pub fn new(kind: Kind) -> Self {
        PlaneAir {
            core: StepCore::default(),
            kind,
            to: ToLoiter::default(),
            phase: Phase::Idle,
            acc: Acc::default(),
            result: Map::new(),
            climb: Vec::new(),
            raised: Vec::new(),
            measured: Vec::new(),
        }
    }

    fn duration(&self) -> u64 {
        match self.kind {
            Kind::FirstFlight => FIRST_FLIGHT_MS,
            Kind::TrimAir => TRIM_MS,
            Kind::AirspeedCal => AIRSPEED_CAL_MS,
            Kind::TecsMeasure => TECS_PHASE_MS * 3,
        }
    }

    fn surface_channels(cx: &Cx) -> Vec<u8> {
        (1..=16u8)
            .filter(|k| {
                cx.params
                    .get(&format!("SERVO{k}_FUNCTION"))
                    .is_some_and(|f| ardupilot_plane::surface_test(f as u8).is_some())
            })
            .collect()
    }

    fn begin_measure(&mut self, cx: &mut Cx) {
        let switch = match self.kind {
            Kind::TrimAir => Some("SERVO_AUTO_TRIM"),
            Kind::AirspeedCal => Some("ARSPD_AUTOCAL"),
            _ => None,
        };
        if let Some(n) = switch {
            self.measured.push(n);
            cx.params.set_temporary(n, 1.0);
        }
        match self.kind {
            Kind::TrimAir | Kind::AirspeedCal => {}
            Kind::TecsMeasure => {
                self.start_tecs_stage(cx, 0);
                return;
            }
            Kind::FirstFlight => {}
        }
        self.phase = Phase::Measuring { since: cx.now };
    }

    /// TECS stages: 0 full-throttle climb, 1 idle glide at cruise, 2 idle
    /// dive at maximum airspeed. The FC limits are raised for the stage so
    /// TECS saturates (throttle at max, or at zero), and restored after.
    fn start_tecs_stage(&mut self, cx: &mut Cx, stage: u8) {
        let h = height(cx).unwrap_or(PLANE_LOITER_ALT_M);
        self.climb.clear();
        match stage {
            0 => {
                self.raise(cx, "TECS_CLMB_MAX", 20.0);
                flight::change_alt(cx, h + 150.0, 0.0);
            }
            1 | 2 => {
                for (n, v) in [("TECS_SINK_MAX", 20.0f32), ("THR_MAX", 0.0)] {
                    self.raise(cx, n, v);
                }
                if stage == 2 {
                    if let Some(n) = cx.params.first_present(ardupilot_plane::AIRSPEED_MAX) {
                        if let Some(max) = cx.params.get(n) {
                            flight::change_speed(cx, max);
                        }
                    }
                }
                flight::change_alt(cx, (h - 150.0).max(TECS_FLOOR_M - 20.0), 0.0);
            }
            _ => {}
        }
        self.phase = Phase::Tecs {
            stage,
            since: cx.now,
        };
    }

    /// Sets a limit for the running stage only.
    fn raise(&mut self, cx: &mut Cx, name: &'static str, v: f32) {
        if !self.raised.contains(&name) {
            self.raised.push(name);
        }
        cx.params.set_temporary(name, v);
    }

    /// Puts the FC limits the stages raised back.
    fn put_back(&mut self, cx: &mut Cx) {
        for n in self.raised.drain(..) {
            cx.params.put_back(n);
        }
    }

    /// The step stopped short: every value it changed goes back, the measured
    /// limits too. A put-back replaces a write of the same name still
    /// pending, and if that write already went out it lands first.
    fn put_back_all(&mut self, cx: &mut Cx) {
        self.put_back(cx);
        for n in self.measured.drain(..) {
            cx.params.put_back(n);
        }
    }

    /// Writes a measured limit. It lasts once the step completes.
    fn write_measured(&mut self, cx: &mut Cx, name: &'static str, v: f32) {
        self.raised.retain(|n| *n != name);
        if !self.measured.contains(&name) {
            self.measured.push(name);
        }
        cx.params.set_temporary(name, v);
    }

    /// A value the stage needs was refused: it could not have been put back.
    fn refused(&self, cx: &Cx) -> bool {
        let mut names = self.raised.iter().chain(&self.measured);
        names.any(|n| !cx.params.holds(n))
    }

    fn end_tecs(&mut self, cx: &mut Cx) {
        self.put_back(cx);
        if let Some(n) = cx.params.first_present(ardupilot_plane::AIRSPEED_CRUISE) {
            let cruise = cx
                .params
                .get(n)
                .map(|c| if n == "TRIM_ARSPD_CM" { c / 100.0 } else { c });
            if let Some(c) = cruise {
                flight::change_speed(cx, c);
            }
        }
        plane_loiter(cx, PLANE_LOITER_ALT_M);
    }

    fn finish(&mut self, cx: &mut Cx) {
        match self.kind {
            Kind::FirstFlight => {
                let err = self.acc.att_err_rms();
                let thr = self.acc.throttle_mean();
                cx.data.baseline_track_err_deg = err;
                cx.data.cruise_throttle = thr;
                if let Some(t) = thr {
                    cx.params.set("TRIM_THROTTLE", t.round());
                }
                self.result = obj([
                    ("trim_throttle", json!(thr.map(|t| t.round()))),
                    ("track_err_rms_deg", json!(err)),
                    (
                        "airspeed_excess_mps",
                        json!(self.acc.airspeed_excess_mean()),
                    ),
                    ("vibration_max", json!(self.acc.vibe_max)),
                ]);
                self.phase = Phase::ReadBack;
            }
            Kind::TrimAir => {
                for k in Self::surface_channels(cx) {
                    cx.params.read(&format!("SERVO{k}_TRIM"));
                }
                self.phase = Phase::ReadBack;
            }
            Kind::AirspeedCal => {
                cx.params.set("ARSPD_AUTOCAL", 0.0);
                cx.params.read("ARSPD_RATIO");
                self.phase = Phase::ReadBack;
            }
            Kind::TecsMeasure => {
                self.end_tecs(cx);
                self.phase = Phase::ReadBack;
            }
        }
    }

    fn read_back(&mut self, cx: &mut Cx) {
        let missing: Vec<&str> = match self.kind {
            Kind::FirstFlight => ["trim_throttle", "track_err_rms_deg"]
                .into_iter()
                .filter(|k| self.result.get(*k).is_none_or(Value::is_null))
                .collect(),
            Kind::TrimAir => {
                let trims: Map<String, Value> = Self::surface_channels(cx)
                    .into_iter()
                    .filter_map(|k| {
                        cx.params
                            .get(&format!("SERVO{k}_TRIM"))
                            .map(|v| (format!("SERVO{k}_TRIM"), json!(v)))
                    })
                    .collect();
                self.result = obj([("trims", Value::Object(trims))]);
                Vec::new()
            }
            Kind::AirspeedCal => {
                let ratio = cx.params.get("ARSPD_RATIO");
                self.result = obj([("arspd_ratio", json!(ratio))]);
                ratio
                    .is_none()
                    .then_some("arspd_ratio")
                    .into_iter()
                    .collect()
            }
            Kind::TecsMeasure => TECS_LIMITS
                .into_iter()
                .filter(|k| !self.result.contains_key(*k))
                .collect(),
        };
        if !missing.is_empty() {
            self.result.insert("not_measured".into(), json!(missing));
        }
        // A TECS stage that never saturated leaves its limit as it was; the
        // others stand on their own.
        let nothing = match self.kind {
            Kind::TecsMeasure => missing.len() == TECS_LIMITS.len(),
            _ => !missing.is_empty(),
        };
        self.phase = Phase::Idle;
        if nothing {
            self.put_back_all(cx);
            self.core.result = Some(std::mem::take(&mut self.result));
            self.core.fail("setup.blocker.not_measured");
            return;
        }
        for n in self.measured.drain(..) {
            cx.params.keep(n);
        }
        self.core.done(std::mem::take(&mut self.result));
    }
}

fn mean(v: &[f32]) -> Option<f32> {
    (!v.is_empty()).then(|| v.iter().sum::<f32>() / v.len() as f32)
}

impl Step for PlaneAir {
    fn id(&self) -> &'static str {
        match self.kind {
            Kind::FirstFlight => "first_flight",
            Kind::TrimAir => "trim_air",
            Kind::AirspeedCal => "airspeed_cal",
            Kind::TecsMeasure => "tecs_measure",
        }
    }

    fn core(&self) -> &StepCore {
        &self.core
    }

    fn core_mut(&mut self) -> &mut StepCore {
        &mut self.core
    }

    fn flight(&self) -> bool {
        true
    }

    fn flight_floor(&self, _cx: &Cx) -> Option<f32> {
        matches!(self.phase, Phase::Measuring { .. } | Phase::Tecs { .. })
            .then_some(flight::PLANE_FLOOR_M)
    }

    fn hop(&self) -> Option<&Hop> {
        Some(self.to.hop())
    }

    fn hop_mut(&mut self) -> Option<&mut Hop> {
        Some(self.to.hop_mut())
    }

    fn optional(&self) -> bool {
        self.kind != Kind::FirstFlight
    }

    fn skip_reason(&self, cx: &Cx) -> Option<&'static str> {
        match self.kind {
            Kind::AirspeedCal if cx.params.get("ARSPD_TYPE").unwrap_or(0.0) == 0.0 => {
                Some("no_airspeed_sensor")
            }
            Kind::AirspeedCal if !cx.params.has("ARSPD_AUTOCAL") => Some("not_applicable"),
            _ => None,
        }
    }

    fn begin(&mut self, cx: &mut Cx) {
        *self = PlaneAir::new(self.kind);
        self.core.body_variant = (cx.adapter.class == Class::Vtol).then_some("vtol");
        self.core
            .wait_user(vec![Action::take_off("start"), Action::danger("abort")]);
    }

    fn tick(&mut self, cx: &mut Cx) {
        match self.phase {
            Phase::Idle => {}
            Phase::Positioning => {
                self.to.tick(cx);
                if let Some(w) = self.to.failed {
                    self.phase = Phase::Idle;
                    self.core.fail(&format!("setup.blocker.{w}"));
                } else if self.to.ready {
                    if self.kind == Kind::FirstFlight {
                        if let Some((_, s, _)) = cx.fc.wind {
                            if s > super::first_hover::MAX_START_WIND {
                                self.phase = Phase::Idle;
                                self.core.result = Some(obj([("wind_mps", json!(s))]));
                                self.core.fail("setup.blocker.wind");
                                return;
                            }
                        } else {
                            self.core.set_live("wind", "unavailable");
                        }
                    }
                    self.begin_measure(cx);
                }
            }
            Phase::Measuring { since } => {
                self.acc.sample(cx.fc, cx.now);
                let el = cx.now.saturating_sub(since);
                self.core.progress = Some((el as f32 / self.duration() as f32).min(1.0));
                if let Some(t) = self.acc.throttle_mean() {
                    self.core.set_live("throttle_pct", t.round());
                }
                if el >= self.duration() {
                    self.finish(cx);
                }
            }
            Phase::Tecs { stage, since } => {
                // The raised limits (THR_MAX 0 above all) are for the GUIDED flight the
                // stage commanded. In any other mode (the pilot's switch, a failsafe)
                // they are put back at once and the stage stops.
                if !flight::in_mode(cx, Mode::Guided) {
                    self.put_back_all(cx);
                    self.phase = Phase::Idle;
                    self.core.fail("setup.blocker.mode_changed");
                    return;
                }
                if self.refused(cx) {
                    cx.params.take_failed();
                    self.put_back_all(cx);
                    self.end_tecs(cx);
                    self.phase = Phase::Idle;
                    self.core.fail("setup.blocker.param_write_failed");
                    return;
                }
                let el = cx.now.saturating_sub(since);
                if el > TECS_SETTLE_MS {
                    if let Some(c) = cx.fc.climb {
                        self.climb.push(c);
                    }
                }
                self.core.progress =
                    Some((stage as f32 + (el as f32 / TECS_PHASE_MS as f32).min(1.0)) / 3.0);
                // A sinking stage ends the moment it reaches the floor: waiting out the
                // settle time there let an idle dive carry on toward the ground.
                let low = stage > 0 && height(cx).is_some_and(|h| h < TECS_FLOOR_M);
                if el >= TECS_PHASE_MS || low {
                    let m = mean(&self.climb);
                    match stage {
                        0 => {
                            if let Some(m) = m.filter(|m| *m > 0.5) {
                                let v = (TECS_MARGIN * m * 10.0).round() / 10.0;
                                self.result.insert("climb_measured_mps".into(), json!(m));
                                self.result.insert("TECS_CLMB_MAX".into(), json!(v));
                                self.write_measured(cx, "TECS_CLMB_MAX", v);
                            }
                            // Climb done: back to the loiter height before gliding.
                            self.start_tecs_stage(cx, 1);
                        }
                        1 => {
                            if let Some(m) = m.filter(|m| *m < -0.2) {
                                let v = ((-m) * 10.0).round() / 10.0;
                                self.result.insert("TECS_SINK_MIN".into(), json!(v));
                                self.write_measured(cx, "TECS_SINK_MIN", v);
                            }
                            self.start_tecs_stage(cx, 2);
                        }
                        _ => {
                            if let Some(m) = m.filter(|m| *m < -0.5) {
                                let v = (TECS_MARGIN * (-m) * 10.0).round() / 10.0;
                                self.result
                                    .insert("sink_max_measured_mps".into(), json!(-m));
                                self.result.insert("TECS_SINK_MAX".into(), json!(v));
                                self.write_measured(cx, "TECS_SINK_MAX", v);
                            }
                            self.finish(cx);
                        }
                    }
                }
            }
            Phase::ReadBack => match writes_settled(cx) {
                None => {}
                Some(Err(_)) => {
                    self.put_back_all(cx);
                    self.phase = Phase::Idle;
                    self.core.fail("setup.blocker.param_write_failed");
                }
                Some(Ok(())) => self.read_back(cx),
            },
        }
    }

    fn action(&mut self, id: &str, _args: &Map<String, Value>, cx: &mut Cx) -> Result<(), ActErr> {
        match id {
            "start" => {
                request_streams(cx.out);
                self.acc = Acc::default();
                self.result.clear();
                self.to.start(cx);
                self.phase = Phase::Positioning;
                self.core.blockers.clear();
                self.core.running();
                self.core.actions = vec![Action::danger("abort")];
                Ok(())
            }
            _ => Err("unknown_action"),
        }
    }

    fn abort(&mut self, cx: &mut Cx) {
        self.put_back_all(cx);
        self.phase = Phase::Idle;
    }
}
