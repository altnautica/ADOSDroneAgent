//! The hover's and the velocity box's report.

use super::*;

impl Verify {
    /// The peak speed along box leg `i`, from the velocities the FC reports.
    pub(super) fn note_peak(&mut self, cx: &Cx, i: usize) {
        let Some((l, _)) = cx.fc.local else {
            return;
        };
        let (f, r) = LEGS[i];
        let (s, c) = self.leg_yaw.sin_cos();
        let along = l[3] * (f * c - r * s) + l[4] * (f * s + r * c);
        self.peaks[i] = Some(self.peaks[i].unwrap_or(0.0).max(along));
    }

    /// The hover (and the box, where one was flown) is over: its report, and
    /// down.
    pub(super) fn after_hover(&mut self, cx: &mut Cx) {
        let hover = self.hover.att_err_rms();
        self.result
            .insert("hover_att_err_rms_deg".into(), json!(hover));
        if !plane_part(cx) {
            let os = self
                .peaks
                .map(|p| p.map(|p| (overshoot(p, BOX_SPEED) * 100.0).round() / 100.0));
            self.result.insert(
                "box_att_err_rms_deg".into(),
                json!(self.box_acc.att_err_rms()),
            );
            self.result.insert("box_overshoot".into(), json!(os));
            if os.contains(&None) {
                self.missing.push("box_overshoot");
            }
        }
        let base = cx.data.baseline_att_err_deg;
        match hover.zip(base) {
            Some((h, b)) => {
                let c = compare(h, b);
                self.result
                    .insert("copter_worse".into(), json!([c[0].2, c[1].2]));
                self.result
                    .insert("baseline_att_err_rms_deg".into(), json!(b));
            }
            None if hover.is_none() => self.missing.push("attitude_error"),
            None => self.missing.push("first_attitude_error"),
        }
        self.hop.land(cx);
        self.phase = Phase::Land;
    }
}
