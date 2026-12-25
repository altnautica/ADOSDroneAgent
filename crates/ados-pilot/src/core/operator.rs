//! Operator-facing queries and settings: readiness, the RC ADOS slot, leaving
//! the tuning owner, link loss and the control mode in force.

use ados_protocol::pilot::{ControlMode, Owner, VehicleClass};

use super::{Out, Pilot};

/// A detection batch this recent shows the vision engine is running, ms.
const CAMERA_PERSONS_RECENT_MS: u64 = 5_000;

impl Pilot {
    /// Every readiness item, including the setup engine's.
    pub fn readiness(&self, now_ms: u64) -> Vec<ados_protocol::pilot::Readiness> {
        let sensors = crate::sensor_readiness::SensorCtx {
            lidar: &self.lidar,
            avoid_on: self.settings.pilot.avoid != ados_protocol::pilot::AvoidMode::Off,
            mounts: &self.settings.pilot.fc_sensors,
            nav_imu: &self.nav_imu,
            nav_set: self.nav_imu.set_reported().then_some(self.nav_set),
        };
        let mut items = crate::readiness::items(
            &self.fc,
            self.control_mode(),
            self.settings.pilot.place_class,
            self.settings.pilot.rc_receiver,
            self.settings.pilot.effective_margin_m(),
            self.sessions.owner.is_some(),
            &sensors,
            now_ms,
        );
        // A vehicle the pilot does not fly has no aircraft setup here.
        let set_up = self.fc.vehicle_class() != VehicleClass::Surface;
        if let Some(v) = self.setup_needed.as_ref().filter(|_| set_up) {
            items.push(ados_protocol::pilot::Readiness {
                id: "setup_needed".into(),
                ok: v.is_none(),
                severity: ados_protocol::pilot::Severity::Block,
                msg: v
                    .as_ref()
                    .map_or_else(|| "Aircraft setup complete".into(), |n| n.msg.clone()),
                params: Vec::new(),
                fix: v
                    .as_ref()
                    .map(|n| ados_protocol::pilot::ReadinessFix::SetupStep {
                        step: n.step.clone(),
                    }),
            });
        }
        if let Some(item) = self.mission_inferred() {
            items.push(item);
        }
        // Only while unverified, and its own id: Take control (which brakes)
        // stays allowed; arming, a launch and every goal are refused.
        if let Some(p) = self.position_unverified(now_ms) {
            items.push(ados_protocol::pilot::Readiness {
                id: "position_check".into(),
                ok: false,
                severity: ados_protocol::pilot::Severity::Block,
                msg: super::position_check::readiness_msg(&p),
                params: Vec::new(),
                fix: None,
            });
        }
        if let Some(item) = self.place_class_item() {
            items.push(item);
        }
        if let Some(item) = self.extnav_settle_item(now_ms) {
            items.push(item);
        }
        items.extend(self.no_rc_items());
        // The Balance check gates only the steady take-off: with it off,
        // every launch is the FC's own take-off, as in 0.117.
        if let Some(item) = self
            .airframe
            .readiness(&self.fc)
            .filter(|_| self.supervised_liftoff_applies())
        {
            items.push(item);
        }
        if let Some(item) = self.liftoff_switch_item() {
            items.push(item);
        }
        items.extend(self.camera_persons_item(now_ms));
        items
    }

    /// `camera_persons`, while the vision engine sends batches: whether the
    /// people its camera boxes can be placed for the person guard. Without a
    /// calibrated camera, or while where it points is not known, they cannot,
    /// and the checklist says so.
    fn camera_persons_item(&self, now_ms: u64) -> Option<ados_protocol::pilot::Readiness> {
        use crate::obstacles::BoxPlace;
        let (place, at) = self.obstacles.movers.box_place?;
        if now_ms.saturating_sub(at) > CAMERA_PERSONS_RECENT_MS {
            return None;
        }
        let msg = match place {
            BoxPlace::On | BoxPlace::NoPose => "Camera places people for the person guard",
            BoxPlace::NoGeometry => {
                "Camera not calibrated: set its field of view and mount pitch to place people"
            }
            BoxPlace::NoCameraPose => {
                "Camera people not placed: where the camera points is not known"
            }
            BoxPlace::LooksDown => "Camera people not placed: the camera looks down",
        };
        Some(ados_protocol::pilot::Readiness {
            id: "camera_persons".into(),
            ok: matches!(place, BoxPlace::On | BoxPlace::NoPose),
            severity: ados_protocol::pilot::Severity::Warn,
            msg: msg.into(),
            params: Vec::new(),
            fix: None,
        })
    }

    /// `place_class`, in a confined place only: the margin is measured from
    /// the propeller tips, so their radius must be known. It blocks in `ados`
    /// mode and warns otherwise.
    fn place_class_item(&self) -> Option<ados_protocol::pilot::Readiness> {
        let p = &self.settings.pilot;
        if p.place_class != ados_protocol::pilot::PlaceClass::Confined {
            return None;
        }
        let ok = p.prop_tip_radius_m.is_some();
        let severity = if ok || self.control_mode() == ControlMode::Ados {
            ados_protocol::pilot::Severity::Block
        } else {
            ados_protocol::pilot::Severity::Warn
        };
        Some(ados_protocol::pilot::Readiness {
            id: "place_class".into(),
            ok,
            severity,
            msg: if ok {
                format!(
                    "Confined place: {:.2} m from obstacles",
                    p.effective_margin_m()
                )
            } else {
                "Confined profile needs the vehicle's outer radius: props, guards or cage (pilot.prop_tip_radius_m)"
                    .into()
            },
            params: Vec::new(),
            fix: None,
        })
    }

    /// The warning that the mission state is inferred: an ArduPilot older
    /// than 4.5 sends no mission state in MISSION_CURRENT, so the router
    /// works it out from the sequence alone (`source: "fallback"`).
    fn mission_inferred(&self) -> Option<ados_protocol::pilot::Readiness> {
        let m = self.mission.as_ref()?;
        (m.source == "fallback"
            && m.state != "none"
            && self.fc.firmware == Some(crate::fc_profile::Firmware::Ardupilot))
        .then(|| ados_protocol::pilot::Readiness {
            id: "mission_inferred".into(),
            ok: false,
            severity: ados_protocol::pilot::Severity::Warn,
            msg: "FC firmware < 4.5: mission state is inferred".into(),
            params: Vec::new(),
            fix: None,
        })
    }

    /// The setup engine knows the FC identity: its stored airframe record
    /// and the wizard's propeller size.
    pub fn load_airframe(
        &mut self,
        uid: &str,
        record: Option<crate::airframe::Record>,
        prop_in: Option<f32>,
    ) {
        let tip = self.settings.pilot.prop_tip_radius_m;
        self.airframe.load(uid, record, prop_in, tip);
    }

    /// `airframe_reset`: the operator rebalanced the airframe; what was
    /// learned for this FC is forgotten (the next lift-off probes again).
    /// On the ground only.
    pub(super) fn airframe_reset(&mut self) -> Result<(), String> {
        if self.fc.armed && !self.fc.landed() {
            return Err("airborne".into());
        }
        self.airframe.reset();
        tracing::info!(target: "ados_pilot", "pilot_airframe_reset");
        Ok(())
    }

    pub fn set_rc_ados_position(&mut self, slot: u8) {
        self.settings.control.rc_ados_position = slot;
        self.out.push(Out::Persist {
            section: "control",
            key: "rc_ados_position",
            value: slot.to_string(),
        });
    }

    /// The setup engine asks the FC for `mode` on its own link: its change
    /// to it is the operator's, never an FC failsafe.
    pub fn note_setup_mode(&mut self, mode: u32, now_ms: u64) {
        self.own_mode = Some((mode, now_ms));
    }

    /// Leave the setup engine's `tuning` owner. Airborne: fly as `pilot` from a
    /// hold here (back in GUIDED), or on a VTOL in the FC's own hold; on the
    /// ground: idle or whatever came before. During an FC failsafe the FC keeps
    /// flying it (`fc_mode`), and so it does after the wizard's own return or
    /// land (its abort RTL), even before the FC's heartbeat shows that mode,
    /// and always on a firmware the pilot does not fly.
    pub fn exit_tuning(&mut self, now_ms: u64) {
        if self.owner() != Owner::Tuning {
            return;
        }
        self.auth.exit_tuning();
        let asked = std::mem::take(&mut self.setup_lift);
        if !self.fc.armed {
            self.set_owner(Owner::Idle, "tuning-end");
            return;
        }
        if self.fc.landed() {
            return;
        }
        let returning = self.is_returning(self.fc.custom_mode)
            || self.own_mode.is_some_and(|(m, t)| {
                now_ms.saturating_sub(t) < super::OWN_MODE_WINDOW_MS && self.is_returning(m)
            });
        if returning || self.fc_failsafe || self.fc.unflown().is_some() {
            self.set_owner(Owner::FcMode, "tuning-end");
        } else if self.fc.vehicle_class() == VehicleClass::Vtol {
            self.hold_in_fc("tuning-end", now_ms);
        } else {
            if !self.in_guided() {
                let g = self.family().guided();
                self.set_mode(g, now_ms);
            }
            self.set_owner(Owner::Pilot, "tuning-end");
            self.engage_pilot(now_ms);
        }
        self.finish_setup_stop(asked, now_ms);
    }

    /// A mode in which the FC returns or lands on its own.
    fn is_returning(&self, mode: u32) -> bool {
        let fam = self.family();
        fam.is_rtl(mode)
            || fam.is_land(mode)
            || mode == crate::modes::copter::LAND && fam == crate::modes::Family::Copter
            || fam == crate::modes::Family::Plane
                && matches!(
                    mode,
                    crate::modes::plane::LOITER | crate::modes::plane::QLAND
                )
    }

    /// No operator surface heard from for `pilot.link_loss_s`.
    pub fn link_lost(&self, now_ms: u64) -> bool {
        let window = u64::from(self.settings.pilot.link_loss_s) * 1000;
        self.fs
            .timers
            .surface_silence_ms(now_ms)
            .is_some_and(|s| s >= window)
    }

    /// The control mode now in force: the configured one on a vehicle the
    /// pilot flies, else the FC's own controls ([`crate::fc::FcState::unflown`]).
    pub fn control_mode(&self) -> ControlMode {
        match self.fc.unflown() {
            None => self.settings.control.mode,
            Some(_) => ControlMode::FcManual,
        }
    }
}
