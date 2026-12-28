//! When somebody last used the flight controller through this router.
//!
//! The agent may restart the flight controller for a setting that applies at
//! its next start. That must not cut off an operator's sticks, a change they
//! are making or a transfer, so this notes the last of each that passed. What
//! runs by itself does not count: heartbeats, corrections, sensor feeds, and
//! requests for a message or its rate.
//!
//! A calibration goes on for minutes after the one command that starts it, while
//! somebody turns the aircraft around, so it counts until its result comes, it is
//! cancelled, or [`CALIBRATION_FOR`] passed without a word of it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use ados_protocol::mavlink::{msg_id, payload, Frames};
use serde_json::{json, Value};

use super::{locked, FcConnection};

/// What somebody does with the flight controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    Sticks,
    /// Parameters, a mission, a log or a file, in either direction.
    Transfer,
    Change,
    Calibration,
}

impl Use {
    fn as_str(self) -> &'static str {
        match self {
            Self::Sticks => "sticks",
            Self::Transfer => "transfer",
            Self::Change => "change",
            Self::Calibration => "calibration",
        }
    }
}

/// `COMMAND_INT` and `COMMAND_LONG` carry the command number here.
const COMMAND_OFFSET: usize = 28;

/// How long a calibration is taken to go on that says nothing: most report
/// their steps as text and end without a message of their own.
const CALIBRATION_FOR: Duration = Duration::from_secs(300);

/// MAG_CAL_PROGRESS and MAG_CAL_REPORT.
const MAG_CAL_PROGRESS: u32 = 191;
const MAG_CAL_REPORT: u32 = 192;

/// The command number of a COMMAND_INT or COMMAND_LONG.
fn command_of(frame: &[u8]) -> Option<u16> {
    if !matches!(msg_id(frame)?, 75 | 76) {
        return None;
    }
    // MAVLink 2 trims trailing zero bytes.
    let at = |i| payload(frame).and_then(|p| p.get(i).copied()).unwrap_or(0);
    Some(u16::from_le_bytes([
        at(COMMAND_OFFSET),
        at(COMMAND_OFFSET + 1),
    ]))
}

/// Whether a client's `frame` starts a calibration (`Some(true)`) or ends one.
fn calibration(frame: &[u8]) -> Option<bool> {
    match command_of(frame)? {
        // PREFLIGHT_CALIBRATION; one with no sensor named cancels.
        241 => {
            let params = payload(frame)?.get(..COMMAND_OFFSET)?;
            Some(params.iter().any(|b| *b != 0))
        }
        // DO_START_MAG_CAL, DO_ACCEPT_MAG_CAL, DO_CANCEL_MAG_CAL.
        42424 => Some(true),
        42425 | 42426 => Some(false),
        _ => None,
    }
}

/// The use a client's `frame` is, if any.
fn client_use(frame: &[u8]) -> Option<Use> {
    match msg_id(frame)? {
        // MANUAL_CONTROL, RC_CHANNELS_OVERRIDE.
        69 | 70 => Some(Use::Sticks),
        // PARAM_REQUEST_READ and _LIST, the mission messages, FILE_TRANSFER,
        // LOG_REQUEST_LIST to LOG_REQUEST_END, PARAM_EXT_*.
        20 | 21 | 37..=45 | 47 | 51 | 73 | 110 | 117..=122 | 320..=324 => Some(Use::Transfer),
        // SET_MODE, PARAM_SET, the setpoints, SERIAL_CONTROL.
        11 | 23 | 82 | 84 | 86 | 126 => Some(Use::Change),
        75 | 76 => {
            let command = command_of(frame)?;
            // SET_MESSAGE_INTERVAL, REQUEST_MESSAGE and the older requests.
            (!matches!(command, 511 | 512 | 519..=528)).then_some(Use::Change)
        }
        _ => None,
    }
}

#[derive(Debug, Default)]
struct Noted {
    last: Option<(Use, Instant)>,
    /// When a calibration that has not ended was last heard of. Kept apart from
    /// `last`, which any later use replaces.
    calibrating: Option<Instant>,
}

/// The last use noted.
#[derive(Debug, Default)]
pub(crate) struct ClientUse {
    noted: Mutex<Noted>,
}

impl ClientUse {
    /// `data` goes to the flight controller for a client.
    pub(super) fn sent(&self, data: &[u8], now: Instant) {
        for frame in Frames::new(data) {
            let Some(used) = client_use(frame) else {
                continue;
            };
            let mut noted = locked(&self.noted);
            noted.last = Some((used, now));
            if let Some(starts) = calibration(frame) {
                noted.calibrating = starts.then_some(now);
            }
        }
    }

    /// `frame` came from the flight controller. A log is asked for once and
    /// then sent for minutes, and a compass calibration reports until its result
    /// is taken.
    pub(super) fn received(&self, frame: &[u8], now: Instant) {
        let (used, calibrating) = match msg_id(frame) {
            Some(110 | 120) => (Use::Transfer, None),
            Some(MAG_CAL_PROGRESS) => (Use::Calibration, Some(Some(now))),
            // The other compasses may go on: their progress says so.
            Some(MAG_CAL_REPORT) => (Use::Calibration, Some(None)),
            _ => return,
        };
        let mut noted = locked(&self.noted);
        noted.last = Some((used, now));
        if let Some(calibrating) = calibrating {
            noted.calibrating = calibrating;
        }
    }

    fn to_value(&self, now: Instant) -> Value {
        let noted = locked(&self.noted);
        let since = |at| now.saturating_duration_since(at);
        if noted
            .calibrating
            .is_some_and(|at| since(at) < CALIBRATION_FOR)
        {
            return json!({"kind": Use::Calibration.as_str(), "age_ms": 0});
        }
        noted.last.map_or(
            Value::Null,
            |(used, at)| json!({"kind": used.as_str(), "age_ms": since(at).as_millis() as u64}),
        )
    }
}

impl FcConnection {
    /// The last use of the flight controller, `{"kind", "age_ms"}`; null while
    /// this router has seen none. A calibration that goes on is in use now.
    pub fn client_use(&self) -> Value {
        self.client_use.to_value(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::mavlink::ardupilotmega::{
        MavCmd, MavMessage, COMMAND_LONG_DATA, HEARTBEAT_DATA, LOG_DATA_DATA, MANUAL_CONTROL_DATA,
        PARAM_REQUEST_LIST_DATA, PARAM_SET_DATA,
    };
    use ados_protocol::mavlink::{serialize_v2, MavHeader};

    fn frame(m: MavMessage) -> Vec<u8> {
        serialize_v2(MavHeader::default(), &m).unwrap()
    }

    fn command(command: MavCmd) -> Vec<u8> {
        frame(MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
            command,
            ..Default::default()
        }))
    }

    #[test]
    fn what_a_person_does_counts_and_what_runs_by_itself_does_not() {
        let now = Instant::now();
        let kind = |bytes: &[u8]| {
            let u = ClientUse::default();
            u.sent(bytes, now);
            u.to_value(now)["kind"].as_str().map(str::to_owned)
        };
        let sticks = frame(MavMessage::MANUAL_CONTROL(MANUAL_CONTROL_DATA::default()));
        let list = MavMessage::PARAM_REQUEST_LIST(PARAM_REQUEST_LIST_DATA::default());
        let set = frame(MavMessage::PARAM_SET(PARAM_SET_DATA::default()));
        assert_eq!(kind(&sticks).as_deref(), Some("sticks"));
        assert_eq!(kind(&frame(list)).as_deref(), Some("transfer"));
        assert_eq!(kind(&set).as_deref(), Some("change"));
        let calibrate = command(MavCmd::MAV_CMD_PREFLIGHT_CALIBRATION);
        assert_eq!(kind(&calibrate).as_deref(), Some("change"));

        let mut quiet = frame(MavMessage::HEARTBEAT(HEARTBEAT_DATA::default()));
        quiet.extend(command(MavCmd::MAV_CMD_SET_MESSAGE_INTERVAL));
        quiet.extend(command(MavCmd::MAV_CMD_REQUEST_MESSAGE));
        assert_eq!(kind(&quiet), None);
    }

    #[test]
    fn a_log_counts_for_as_long_as_it_comes() {
        let u = ClientUse::default();
        let start = Instant::now();
        let later = start + std::time::Duration::from_secs(60);
        u.received(
            &frame(MavMessage::LOG_DATA(LOG_DATA_DATA::default())),
            later,
        );
        assert_eq!(u.to_value(later), json!({"kind": "transfer", "age_ms": 0}));
        let heartbeat = frame(MavMessage::HEARTBEAT(HEARTBEAT_DATA::default()));
        u.received(&heartbeat, later + std::time::Duration::from_secs(9));
        let at = later + std::time::Duration::from_secs(10);
        assert_eq!(u.to_value(at)["age_ms"], 10_000);
    }

    #[test]
    fn a_calibration_is_in_use_until_it_ends() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let kind = |u: &ClientUse, s| {
            let v = u.to_value(at(s));
            (v["kind"].as_str().unwrap().to_owned(), v["age_ms"].as_u64())
        };
        let going = ("calibration".to_owned(), Some(0));
        let set = frame(MavMessage::PARAM_SET(PARAM_SET_DATA::default()));
        let from_fc = |id: u32| {
            let mut f = vec![0xFD, 1, 0, 0, 0, 1, 1, 0, 0, 0, 1, 0, 0];
            f[7..10].copy_from_slice(&id.to_le_bytes()[..3]);
            f
        };
        let u = ClientUse::default();
        u.sent(&command(MavCmd::MAV_CMD_DO_START_MAG_CAL), at(0));
        // Something else the operator does meanwhile does not end it.
        u.sent(&set, at(5));
        assert_eq!(kind(&u, 200), going);
        u.received(&from_fc(MAG_CAL_PROGRESS), at(290));
        assert_eq!(kind(&u, 500), going);
        u.received(&from_fc(MAG_CAL_REPORT), at(501));
        assert_eq!(kind(&u, 541), ("calibration".to_owned(), Some(40_000)));

        // One that never reports a result runs out, and a cancelled one ends.
        let accel = |param5| {
            frame(MavMessage::COMMAND_LONG(COMMAND_LONG_DATA {
                command: MavCmd::MAV_CMD_PREFLIGHT_CALIBRATION,
                param5,
                ..Default::default()
            }))
        };
        u.sent(&accel(1.0), at(600));
        assert_eq!(kind(&u, 899), going);
        assert_eq!(kind(&u, 900), ("change".to_owned(), Some(300_000)));
        u.sent(&accel(1.0), at(1000));
        u.sent(&accel(0.0), at(1010));
        assert_eq!(kind(&u, 1050), ("change".to_owned(), Some(40_000)));
    }
}
