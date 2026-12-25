//! The requests of the one-shot command sockets, one enum per socket.
//!
//! Each daemon's command socket takes one newline-terminated JSON object that
//! names its operation in a tag field (`op` on every socket but the GNSS one).
//! The client serialises the enum and the server parses the same enum, so an
//! operation cannot be spelled two ways.
//!
//! Every field is optional on the wire and in the type: a daemon answers a
//! missing field with that field's own error code, which a caller can act on,
//! and an unknown extra field is ignored.
//!
//! ```
//! use ados_protocol::commands::{self, CommandError, RadioCommand};
//!
//! let line = serde_json::to_string(&RadioCommand::Hop { channel: Some(149) }).unwrap();
//! assert_eq!(line, r#"{"op":"hop","channel":149}"#);
//! assert_eq!(
//!     commands::parse::<RadioCommand>(br#"{"op":"jump"}"#),
//!     Err(CommandError::UnknownOp("jump".into()))
//! );
//! ```

use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};

mod ground;
mod node;
mod radio;

pub use ground::{
    ButtonsCommand, CrsfCommand, GroundlinkCommand, HidCommand, PairingCommand, PicCommand,
    TunnelCommand,
};
pub use node::{
    EncoderCommand, GnssCommand, GpioCommand, GpioLevel, NetCommand, SupervisorCommand,
    VideoSourceCommand,
};
pub use radio::{AuxCommand, RadioCommand, WfbCommand};

/// One command socket's request set.
pub trait CommandSet: DeserializeOwned {
    /// The JSON field that names the operation.
    const TAG: &'static str;
    /// Every operation the socket serves.
    const OPS: &'static [&'static str];
}

/// Why a request line is no command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    /// Not JSON, not an object naming an operation, or a field of the wrong type.
    #[error("E_BAD_REQUEST: {0}")]
    Malformed(String),
    /// The named operation is not one of the socket's.
    #[error("E_UNKNOWN_OP: {0}")]
    UnknownOp(String),
}

impl CommandError {
    /// The `{"ok": false, "error": ...}` reply the command sockets answer with.
    pub fn reply(&self) -> Value {
        json!({"ok": false, "error": self.to_string()})
    }
}

/// Parse one request line.
pub fn parse<T: CommandSet>(line: &[u8]) -> Result<T, CommandError> {
    serde_json::from_slice(line).map_err(|e| {
        let op = serde_json::from_slice::<Map<String, Value>>(line)
            .ok()
            .and_then(|m| m.get(T::TAG)?.as_str().map(str::to_string));
        refusal::<T>(op, e)
    })
}

fn refusal<T: CommandSet>(op: Option<String>, e: serde_json::Error) -> CommandError {
    match op {
        Some(op) if !T::OPS.contains(&op.as_str()) => CommandError::UnknownOp(op),
        _ => CommandError::Malformed(e.to_string()),
    }
}

/// Declares a socket's request enum: every field an `Option` that is left out
/// of the JSON when `None`, and the operation list beside it.
macro_rules! command_set {
    (
        $(#[$meta:meta])*
        $name:ident, tag = $tag:literal {
            $(
                $(#[$vmeta:meta])*
                $op:literal => $variant:ident { $( $(#[$fmeta:meta])* $field:ident: $ty:ty ),* $(,)? }
            ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, ::serde::Serialize, ::serde::Deserialize)]
        #[serde(tag = $tag)]
        pub enum $name {
            $(
                $(#[$vmeta])*
                #[serde(rename = $op)]
                $variant {
                    $(
                        $(#[$fmeta])*
                        #[serde(default, skip_serializing_if = "Option::is_none")]
                        $field: Option<$ty>,
                    )*
                },
            )*
        }

        impl $crate::commands::CommandSet for $name {
            const TAG: &'static str = $tag;
            const OPS: &'static [&'static str] = &[$($op),*];
        }
    };
}
pub(crate) use command_set;

#[cfg(test)]
mod tests;
