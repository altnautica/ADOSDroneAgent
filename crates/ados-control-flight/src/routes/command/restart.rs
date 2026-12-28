//! Restarting the flight controller.

use super::*;

/// Restart the flight controller (`MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN`), for a
/// setting that applies at its next start.
///
/// Sent once and never again: a second one that arrives late would restart it
/// twice. Its answer is `Ok(false)` when it refused; one that said nothing may
/// have restarted before it could answer. `Err` when nothing was sent: the
/// vehicle counts as armed, or there is no link to it.
pub async fn restart_autopilot(state: &AppState) -> Result<bool, String> {
    if ados_protocol::armed::vehicle_treated_as_armed(state.state.snapshot_at()) {
        return Err("the vehicle counts as armed".into());
    }
    let restart = command_long(
        MavCmd::MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN,
        [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    );
    let frame = addressed(restart, ados_control_core::fc_target::fc_target(state));
    let once = AckConfig {
        retries: 0,
        ..AckConfig::default()
    };
    match send_awaiting_ack(&state.mavlink, &frame, &once).await {
        Ok(AckOutcome::Acked { result, .. }) => Ok(matches!(
            result,
            MAV_RESULT_ACCEPTED | MAV_RESULT_IN_PROGRESS
        )),
        Ok(AckOutcome::NoAck) => Ok(true),
        Err(e) => Err(e.to_string()),
    }
}
