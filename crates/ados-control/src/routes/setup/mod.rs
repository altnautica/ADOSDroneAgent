//! `/api/v1/setup/*`: onboarding a node and changing its settings as a batch.
//!
//! - [`status`]: the one document every setup surface reads.
//! - [`wizard`]: what the operator finished, skipped or dismissed.
//! - [`detect`] and [`profile`]: what the hardware says this node is, and the
//!   operator's choice.
//! - [`hardware`]: the per-component readiness sweep and its stored snapshot.
//! - [`display`]: the local panel's driver install and touch calibration.
//! - [`cloudflare`]: the tunnel's token, a reachability check and its log.
//! - [`apply`]: several settings sections in one request, undone together when
//!   one is refused.
//! - [`power`]: reboot and power-off.
//!
//! The front serves these behind its setup lane (`ados_control_core::proxy_auth`):
//! on a node that asks for a setup token, every mutation needs it.

pub mod apply;
pub mod board;
pub mod cloudflare;
pub mod detect;
pub mod display;
pub mod hardware;
pub mod model;
pub mod power;
pub mod profile;
pub mod status;
pub mod wizard;

use std::path::Path;

use ados_config::schema;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// `{"ok": true}`: the caller re-reads the status for what changed.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SetupAck {
    pub ok: bool,
}

/// The current time, ISO 8601 to the second.
pub(crate) fn now_iso() -> String {
    let now = OffsetDateTime::now_utc();
    now.replace_nanosecond(0)
        .unwrap_or(now)
        .format(&Rfc3339)
        .unwrap_or_default()
}

/// The effective config, read by JSON pointer.
#[derive(Debug, Clone)]
pub(crate) struct Config(Value);

impl Config {
    /// Read the config at `path`. An unreadable file reads as the defaults, so
    /// the status that would say so is still served. Blocking.
    pub fn read(path: &Path) -> Self {
        Self(schema::effective(path).unwrap_or_else(|error| {
            tracing::warn!(%error, "setup reads the config defaults");
            schema::defaults()
        }))
    }

    pub fn get(&self, pointer: &str) -> &Value {
        self.0.pointer(pointer).unwrap_or(&Value::Null)
    }

    /// The text at `pointer`, empty when it is not text.
    pub fn text(&self, pointer: &str) -> &str {
        self.get(pointer).as_str().unwrap_or("")
    }

    pub fn on(&self, pointer: &str) -> bool {
        self.get(pointer) == &Value::Bool(true)
    }

    pub fn int(&self, pointer: &str) -> i64 {
        self.get(pointer).as_i64().unwrap_or(0)
    }

    /// The objects of the list at `pointer`.
    pub fn list(&self, pointer: &str) -> &[Value] {
        self.get(pointer).as_array().map_or(&[], Vec::as_slice)
    }

    #[cfg(test)]
    pub fn of(yaml: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, yaml).unwrap();
        Self::read(&path)
    }
}
