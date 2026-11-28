//! The `POST /api/command` answer and the `GET /api/commands` catalog.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Serialize;

/// Whether the command completed: `ok` only when the flight controller
/// ACCEPTED it, or the pilot ran its action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CommandStatus {
    Ok,
    Error,
}

/// The flight controller's `COMMAND_ACK` for the command, fields in sorted-key
/// order. Only `observed` is present when no ACK arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CommandAck {
    /// The result is `MAV_RESULT_ACCEPTED`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted: Option<bool>,
    /// A matching ACK arrived within the retry window.
    pub observed: bool,
    /// The raw `MAV_RESULT`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<u8>,
    /// The `MAV_RESULT` name (`ACCEPTED`, `DENIED`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_name: Option<&'static str>,
    /// A `STATUSTEXT` the vehicle sent beside a refusal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statustext: Option<String>,
}

/// The `POST /api/command` answer, fields in sorted-key order. Each command
/// adds its own fields to `status` and `cmd`; a command the flight controller
/// ran carries `ack`, one the pilot ran carries `via` and `action`.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct CommandAnswer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack: Option<CommandAck>,
    /// The pilot action the command ran as.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<&'static str>,
    /// `reposition`: the height above home, metres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_m: Option<f64>,
    /// `takeoff`: the climb height, metres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub altitude: Option<f64>,
    /// The command, by its canonical name.
    pub cmd: String,
    /// `reposition`: the latitude, degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    /// `reposition`: the longitude, degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    /// Why the command did not complete (`status` `error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// `mode`: the flight mode asked for, upper case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// `ekfSourceSet`: the EKF source set selected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set: Option<u8>,
    pub status: CommandStatus,
    /// `pilot` when the pilot ran the command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<&'static str>,
}

impl CommandAnswer {
    /// The `ok` answer for `cmd`, before any send.
    pub fn ok(cmd: impl Into<String>) -> Self {
        Self {
            ack: None,
            action: None,
            alt_m: None,
            altitude: None,
            cmd: cmd.into(),
            lat: None,
            lon: None,
            message: None,
            mode: None,
            set: None,
            status: CommandStatus::Ok,
            via: None,
        }
    }
}

/// The `GET /api/commands` catalog: each dispatchable command's description,
/// by name.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommandCatalog {
    pub commands: BTreeMap<&'static str, &'static str>,
}
