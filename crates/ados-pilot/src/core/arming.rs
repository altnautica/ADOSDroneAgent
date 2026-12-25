//! Kill, arm and disarm answered from the flight controller. The command is
//! sent at once and again every [`ARMING_RESEND_MS`] until the FC answers it:
//! a `COMMAND_ACK`, or a HEARTBEAT showing the state asked for when the ack is
//! lost. A refusing ack, or no answer within [`ARMING_ANSWER_MS`], answers a
//! refusal carrying the FC's own reason.

use ados_protocol::mavlink::ardupilotmega::{MavCmd, MavMessage, MavResult, COMMAND_ACK_DATA};
use ados_protocol::pilot::ActionResult;

use super::Pilot;
use crate::fc::Tx;

/// An unanswered command is sent again this often.
pub const ARMING_RESEND_MS: u64 = 300;
/// The FC must have answered within this long.
pub const ARMING_ANSWER_MS: u64 = 1500;

/// A command that changes the armed state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArmCommand {
    Arm,
    Disarm,
    /// Disarm whatever the vehicle is doing.
    Kill,
}

impl ArmCommand {
    /// The operator action that asks for it.
    fn action(self) -> &'static str {
        match self {
            Self::Arm => "arm",
            Self::Disarm => "disarm",
            Self::Kill => "kill",
        }
    }

    fn arms(self) -> bool {
        self == Self::Arm
    }

    fn frame(self, tx: Tx) -> MavMessage {
        tx.arm(self.arms(), self == Self::Kill)
    }
}

/// An operator's command the FC has not answered yet.
#[derive(Debug, Clone)]
struct Pending {
    cmd: ArmCommand,
    /// The deferred replies: the operator may ask again while it waits.
    replies: Vec<(u64, ActionResult)>,
    asked_ms: u64,
    sent_ms: u64,
    /// The FC refused it in its COMMAND_ACK.
    refused: bool,
    /// Another arming command went out just before: an ack or a HEARTBEAT on
    /// its way may be about that one. No ack counts, and a HEARTBEAT only
    /// once this command has had time to act.
    after_other: bool,
}

#[derive(Debug, Default)]
pub(super) struct Arming {
    pending: Option<Pending>,
    /// The last arming command sent to the FC, whoever asked for it.
    last: Option<(ArmCommand, u64)>,
}

impl Arming {
    /// Hold back `result` when it is the ok of the command now waiting on the
    /// FC, to be answered later with `token`; else `Err(result)`.
    pub(super) fn defer(&mut self, token: u64, result: ActionResult) -> Result<(), ActionResult> {
        match self.pending.as_mut() {
            Some(p) if result.ok && result.name == p.cmd.action() => {
                p.replies.push((token, result));
                Ok(())
            }
            _ => Err(result),
        }
    }
}

impl Pilot {
    /// Send one arming command. A different one still waiting on the FC is
    /// given up, so it is never sent over this one.
    pub(super) fn send_arming(&mut self, cmd: ArmCommand, now_ms: u64) {
        if self.arming.pending.as_ref().is_some_and(|p| p.cmd != cmd) {
            self.answer_arming(Err("busy".into()));
        }
        self.arming.last = Some((cmd, now_ms));
        let m = cmd.frame(self.tx());
        self.mav(m);
    }

    /// The operator asks for `cmd`: sent now, and until the FC answers it.
    pub(super) fn request_arming(&mut self, cmd: ArmCommand, now_ms: u64) {
        let after_other = self
            .arming
            .last
            .is_some_and(|(c, t)| c != cmd && now_ms.saturating_sub(t) < ARMING_ANSWER_MS);
        self.send_arming(cmd, now_ms);
        match self.arming.pending.as_mut() {
            Some(p) => {
                p.asked_ms = now_ms;
                p.sent_ms = now_ms;
                p.refused = false;
            }
            None => {
                self.arming.pending = Some(Pending {
                    cmd,
                    replies: Vec::new(),
                    asked_ms: now_ms,
                    sent_ms: now_ms,
                    refused: false,
                    after_other,
                });
            }
        }
    }

    /// The FC's COMMAND_ACK.
    pub(super) fn arming_ack(&mut self, ack: &COMMAND_ACK_DATA) {
        if ack.command != MavCmd::MAV_CMD_COMPONENT_ARM_DISARM {
            return;
        }
        let Some(p) = self.arming.pending.as_mut().filter(|p| !p.after_other) else {
            return;
        };
        match ack.result {
            MavResult::MAV_RESULT_ACCEPTED => self.answer_arming(Ok(())),
            MavResult::MAV_RESULT_IN_PROGRESS | MavResult::MAV_RESULT_TEMPORARILY_REJECTED => {}
            _ => p.refused = true,
        }
    }

    /// Answer or resend the waiting command from what the FC shows at
    /// `now_ms`: called on each FC HEARTBEAT and on the tick.
    pub(super) fn check_arming(&mut self, now_ms: u64) {
        let Some(p) = self.arming.pending.as_ref() else {
            return;
        };
        let waited = now_ms.saturating_sub(p.asked_ms);
        let heartbeat = self.fc.heartbeat_ms == now_ms;
        let settled = waited >= if p.after_other { ARMING_RESEND_MS } else { 1 };
        if heartbeat && settled && self.fc.armed == p.cmd.arms() {
            self.answer_arming(Ok(()));
        } else if (heartbeat && p.refused) || waited >= ARMING_ANSWER_MS {
            // The FC's STATUSTEXT may trail its ack: it is read at the next
            // HEARTBEAT, or at the deadline.
            let err = match self.fc_arming_text(p.asked_ms) {
                Some(t) => format!("fc_refused:{t}"),
                None if p.refused => "fc_refused".to_owned(),
                None => "fc_no_answer".to_owned(),
            };
            tracing::warn!(target: "ados_pilot", action = p.cmd.action(), err, "pilot_arming_failed");
            self.answer_arming(Err(err));
        } else if !p.refused && now_ms.saturating_sub(p.sent_ms) >= ARMING_RESEND_MS {
            let cmd = p.cmd;
            self.send_arming(cmd, now_ms);
            if let Some(p) = self.arming.pending.as_mut() {
                p.sent_ms = now_ms;
            }
        }
    }

    /// The FC's newest warning about arming since `since_ms`.
    fn fc_arming_text(&self, since_ms: u64) -> Option<String> {
        self.fc
            .statustext
            .iter()
            .rev()
            .take_while(|s| s.at_ms >= since_ms)
            .find(|s| s.v.1.to_ascii_lowercase().contains("arm"))
            .map(|s| s.v.1.clone())
    }

    fn answer_arming(&mut self, verdict: Result<(), String>) {
        let Some(p) = self.arming.pending.take() else {
            return;
        };
        for (token, mut result) in p.replies {
            result.ok = verdict.is_ok();
            result.err = verdict.as_ref().err().cloned();
            self.answer(token, result);
        }
    }
}
