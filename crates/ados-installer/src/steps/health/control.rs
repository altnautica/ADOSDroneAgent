//! The health gate's wait for the native control front (`ados-control`, which
//! owns :8080) after the start step's supervisor restart.
//!
//! `active` alone is not enough: the unit is `Restart=always`, so a binary that
//! exits at once still reads `active` for a moment on every restart. The gate
//! therefore waits for the unit to hold `active` across a settle window with
//! no restart inside it (`NRestarts` and `ActiveEnterTimestampMonotonic` both
//! unchanged).

use std::time::Duration;

use ados_term::exec;

/// The native control front's unit. Under the front marker every install
/// writes it owns :8080, so the REST probe can only answer once it is active.
pub(super) const CONTROL_UNIT: &str = "ados-control.service";

/// How many one-second polls the gate spends waiting for the control front to
/// settle. A supervisor restart cycles the unit in milliseconds (it is PartOf
/// the supervisor), so the bound is for a unit that is crash-looping or was
/// never started, not a slow one.
pub(super) const CONTROL_ACTIVE_POLLS: u32 = 60;
pub(super) const CONTROL_ACTIVE_POLL: Duration = Duration::from_secs(1);

/// Consecutive `active` polls with no restart between them that count as
/// settled. They span 4 s, longer than the unit's `RestartSec=3`, so a unit
/// that exits and restarts shows the restart inside the window.
pub(super) const CONTROL_SETTLE_POLLS: u32 = 5;

/// One `systemctl show` read of a unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct UnitSample {
    /// `ActiveState` (`active`, `activating`, `failed`, ...).
    pub state: String,
    /// `NRestarts`; `None` where systemd does not report it.
    pub n_restarts: Option<u64>,
    /// `ActiveEnterTimestampMonotonic`; changes on every (re)start.
    pub active_enter: Option<u64>,
}

/// Parse `systemctl show -p ActiveState,NRestarts,ActiveEnterTimestampMonotonic`.
pub(super) fn parse_unit_sample(show: &str) -> UnitSample {
    let mut s = UnitSample::default();
    for line in show.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        match key {
            "ActiveState" => s.state = value.to_string(),
            "NRestarts" => s.n_restarts = value.parse().ok(),
            "ActiveEnterTimestampMonotonic" => s.active_enter = value.parse().ok(),
            _ => {}
        }
    }
    s
}

/// The control front's current [`UnitSample`].
pub(super) fn control_sample() -> UnitSample {
    let show = exec::run(
        "systemctl",
        &[
            "show",
            "-p",
            "ActiveState,NRestarts,ActiveEnterTimestampMonotonic",
            CONTROL_UNIT,
        ],
    );
    parse_unit_sample(&show.stdout)
}

/// Poll `probe` until the unit has read `active` on `settle` consecutive polls
/// with the same restart count and activation time, at most `polls` times with
/// `sleep` between. On timeout returns `crash-looping` when the unit reached
/// `active` and then restarted or dropped out, else the last state reported,
/// so the miss says what the unit was doing. Pure given its probe and sleep.
pub(super) fn wait_until_settled(
    mut probe: impl FnMut() -> UnitSample,
    polls: u32,
    settle: u32,
    mut sleep: impl FnMut(),
) -> Result<(), String> {
    let mut held: Option<(UnitSample, u32)> = None;
    let mut cycled = false;
    let mut last = String::new();
    for attempt in 0..polls {
        let sample = probe();
        last = sample.state.clone();
        if sample.state == "active" {
            held = match held.take() {
                Some((base, n))
                    if base.n_restarts == sample.n_restarts
                        && base.active_enter == sample.active_enter =>
                {
                    Some((base, n + 1))
                }
                Some(_) => {
                    cycled = true;
                    Some((sample, 1))
                }
                None => Some((sample, 1)),
            };
            if held.as_ref().is_some_and(|(_, n)| *n >= settle) {
                return Ok(());
            }
        } else if held.take().is_some() {
            cycled = true;
        }
        if attempt + 1 < polls {
            sleep();
        }
    }
    Err(if cycled {
        "crash-looping".to_string()
    } else if last.is_empty() {
        "unknown".to_string()
    } else {
        last
    })
}
