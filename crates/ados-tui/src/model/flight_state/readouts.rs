//! The readouts beside the chip: the link-loss action and countdown (the
//! shared `link-loss.ts`) and the height above ground with its source mark
//! (`chip-inputs.ts` `bottomRowAgl`).

use crate::model::autonomy::{Follow, Pilot};
use crate::model::spec_text::{has_spec_text, spec_text};

/// The text of a link-loss action, or a dash for none or one the spec does
/// not name.
pub fn link_loss_action_text(action: Option<&str>) -> String {
    match action {
        Some(a) if has_spec_text(&format!("pilot.link_loss_action.{a}")) => {
            spec_text(&format!("pilot.link_loss_action.{a}"), &[])
        }
        _ => "—".to_string(),
    }
}

/// The countdown line (`Link lost: Return home in 4 s`), or `None` with no
/// countdown running.
pub fn link_loss_line(p: &Pilot) -> Option<String> {
    let in_s = p.link_loss_in_s?;
    let action = link_loss_action_text(p.link_loss_action.as_deref());
    let secs = (in_s.ceil() as i64).to_string();
    Some(spec_text(
        "flow.link_loss.countdown",
        &[("action", &action), ("in_s", &secs)],
    ))
}

/// Where a height above ground came from. `Held` (the ground level the last
/// rangefinder reading gave) and `Ekf` (the EKF height above home) are not
/// ground measurements now and are marked beside the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AglSource {
    Rangefinder,
    Held,
    Ekf,
}

impl AglSource {
    /// The source a kind names; one it does not name counts as the least sure.
    fn named(source: Option<&str>) -> Self {
        match source {
            Some("rangefinder") => Self::Rangefinder,
            Some("held") => Self::Held,
            _ => Self::Ekf,
        }
    }

    /// The spec's label: `AGL`, `HELD` or `HOME`.
    pub fn text(self) -> String {
        spec_text(
            match self {
                Self::Rangefinder => "agl.source.rangefinder",
                Self::Held => "agl.source.held",
                Self::Ekf => "agl.source.ekf",
            },
            &[],
        )
    }

    /// Whether the value is not a ground measurement.
    pub fn marked(self) -> bool {
        self != Self::Rangefinder
    }
}

/// Height above ground: the pilot kind's `agl_m`, else the follow kind's. The
/// `bool` says whether it came from the follow kind.
pub fn bottom_row_agl(
    pilot: Option<&Pilot>,
    follow: Option<&Follow>,
) -> Option<(f64, AglSource, bool)> {
    if let Some(p) = pilot {
        if let Some(m) = p.agl_m {
            return Some((m, AglSource::named(p.agl_source.as_deref()), false));
        }
    }
    let f = follow?;
    Some((f.agl_m?, AglSource::named(f.agl_source.as_deref()), true))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn link_loss_reads_the_spec_and_a_dash_for_an_unknown_action() {
        assert_eq!(link_loss_action_text(Some("rtl")), "Return home");
        assert_eq!(link_loss_action_text(Some("loiter")), "Hold");
        assert_eq!(link_loss_action_text(Some("warp")), "—");
        assert_eq!(link_loss_action_text(None), "—");
    }

    #[test]
    fn agl_marks_a_height_that_is_not_measured() {
        assert_eq!(AglSource::Rangefinder.text(), "AGL");
        assert_eq!(AglSource::Held.text(), "HELD");
        assert_eq!(AglSource::Ekf.text(), "HOME");
        assert!(!AglSource::Rangefinder.marked());
        assert!(AglSource::Held.marked());
        assert!(AglSource::Ekf.marked());
        assert_eq!(AglSource::named(None), AglSource::Ekf);
    }
}
