//! VTOL transitions by mode switch.

use ados_protocol::mavlink::ardupilotmega::MavVtolState;

use super::{plane_loiter, set_mode, PLANE_LOITER_ALT_M};
use crate::setup::adapters::Mode;
use crate::setup::step::Cx;

/// VTOL transitions by mode switch: ArduPlane refuses
/// MAV_CMD_DO_VTOL_TRANSITION outside AUTO (`QuadPlane::handle_do_vtol_transition`).
/// Forward: `Q_GUIDED_MODE` = 0 then a GUIDED fixed-wing loiter; back:
/// QLOITER, then `Q_GUIDED_MODE` = 1 again (the ADOS profile value). The 0
/// is a temporary value: a run that ends in forward flight puts it back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Transition {
    Idle,
    ToFw { since: u64, sent: u64 },
    ToMc { since: u64, sent: u64 },
    Done,
    Failed,
}

const TRANSITION_TIMEOUT_MS: u64 = 40_000;
const Q_GUIDED_MODE: &str = "Q_GUIDED_MODE";

impl Transition {
    pub fn to_fw(cx: &mut Cx) -> Self {
        cx.params.set_temporary(Q_GUIDED_MODE, 0.0);
        Transition::ToFw {
            since: cx.now,
            sent: 0,
        }
    }

    pub fn to_mc(cx: &mut Cx) -> Self {
        Transition::ToMc {
            since: cx.now,
            sent: 0,
        }
    }

    pub fn tick(&mut self, cx: &mut Cx) {
        match *self {
            Transition::ToFw { since, sent } => {
                if cx.fc.vtol_state == Some(MavVtolState::MAV_VTOL_STATE_FW) {
                    *self = Transition::Done;
                } else if cx.now.saturating_sub(since) > TRANSITION_TIMEOUT_MS
                    || !cx.params.holds(Q_GUIDED_MODE)
                {
                    // With the parameter refused, GUIDED would keep hovering.
                    *self = Transition::Failed;
                } else if cx.params.idle() && cx.now.saturating_sub(sent) > 3000 {
                    plane_loiter(cx, PLANE_LOITER_ALT_M);
                    *self = Transition::ToFw {
                        since,
                        sent: cx.now,
                    };
                }
            }
            Transition::ToMc { since, sent } => {
                if cx.fc.vtol_state == Some(MavVtolState::MAV_VTOL_STATE_MC) {
                    cx.params.set(Q_GUIDED_MODE, 1.0);
                    *self = Transition::Done;
                } else if cx.now.saturating_sub(since) > TRANSITION_TIMEOUT_MS {
                    *self = Transition::Failed;
                } else if cx.now.saturating_sub(sent) > 3000 {
                    set_mode(cx, Mode::Qloiter);
                    *self = Transition::ToMc {
                        since,
                        sent: cx.now,
                    };
                }
            }
            _ => {}
        }
    }
}
