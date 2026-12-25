//! Request decoding and field validation for the command socket.

use ados_protocol::commands::{self, NetCommand};

use super::*;

/// A parsed + field-validated request, ready to apply. Parsing this OUT of the
/// raw bytes is pure (no manager access), so a malformed request is rejected
/// before the service ever locks a manager.
#[derive(Debug, PartialEq)]
pub(super) enum Command {
    Join {
        ssid: String,
        passphrase: Option<String>,
        force: bool,
    },
    Forget {
        name: String,
    },
    Leave,
    Status,
    /// Scan for nearby networks on the station radio.
    Scan,
    /// Toggle the NM autoconnect flag of a saved WiFi profile.
    Autoconnect {
        name: String,
        enabled: bool,
    },
    /// Reconfigure the AP. Every field is optional (the manager applies only the
    /// supplied ones); `enabled` is the start/stop hint.
    ApConfig {
        ssid: Option<String>,
        passphrase: Option<String>,
        channel: Option<u32>,
        enabled: Option<bool>,
    },
    /// Reconfigure the Ethernet IPv4 profile. `static` carries ip + gateway + dns;
    /// `dhcp` carries nothing.
    EthStatic {
        ip: String,
        gateway: String,
        dns: Vec<String>,
    },
    EthDhcp,
    /// Persist the modem config sidecar. The daemon's poll loop reconciles the
    /// live session from the persisted file.
    ModemConfig {
        apn: Option<String>,
        cap_gb: Option<f64>,
        enabled: Option<bool>,
    },
    /// Report the live modem state and the data usage.
    ModemStatus,
    /// Apply (or remove) the share-uplink NAT on the active uplink now.
    ShareUplink {
        enabled: bool,
    },
}

/// The outcome of parsing a request line: an apply-ready [`Command`], or a
/// terminal response for a malformed/unknown request (so the caller can reply
/// without touching a manager).
pub(super) enum Parsed {
    Cmd(Command),
    Reply(Value),
}

/// Parse + field-validate one request line. Pure: no manager access, no I/O,
/// fully unit-testable. A bad-JSON / missing-field / unknown-op request resolves
/// to a terminal [`Parsed::Reply`]; a well-formed request resolves to a command.
pub(super) fn parse_command(line: &[u8]) -> Parsed {
    match commands::parse(line) {
        Ok(NetCommand::WifiJoin {
            ssid,
            passphrase,
            force,
        }) => match ssid {
            Some(ssid) if !ssid.is_empty() => Parsed::Cmd(Command::Join {
                ssid,
                passphrase: passphrase.filter(|p| !p.is_empty()),
                force: force.unwrap_or(false),
            }),
            _ => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_SSID"})),
        },
        Ok(NetCommand::WifiForget { name }) => match name {
            Some(name) if !name.is_empty() => Parsed::Cmd(Command::Forget { name }),
            _ => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_NAME"})),
        },
        Ok(NetCommand::WifiLeave {}) => Parsed::Cmd(Command::Leave),
        Ok(NetCommand::WifiStatus {}) => Parsed::Cmd(Command::Status),
        Ok(NetCommand::WifiScan {}) => Parsed::Cmd(Command::Scan),
        Ok(NetCommand::WifiAutoconnect { name, enabled }) => match (name, enabled) {
            // The manager treats an empty name as `name_required`, so the empty
            // case is forwarded (it is a normal manager result, not a transport
            // error) — but a request that omits `name` entirely is malformed.
            (Some(name), Some(enabled)) => Parsed::Cmd(Command::Autoconnect { name, enabled }),
            (_, None) => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_ENABLED"})),
            (None, _) => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_NAME"})),
        },
        Ok(NetCommand::ApConfig {
            ssid,
            passphrase,
            channel,
            enabled,
        }) => Parsed::Cmd(Command::ApConfig {
            ssid: ssid.filter(|s| !s.is_empty()),
            passphrase: passphrase.filter(|p| !p.is_empty()),
            channel,
            enabled,
        }),
        Ok(NetCommand::EthConfig {
            mode,
            ip,
            gateway,
            dns,
        }) => match mode.as_deref() {
            Some("static") => Parsed::Cmd(Command::EthStatic {
                ip: ip.unwrap_or_default(),
                gateway: gateway.unwrap_or_default(),
                dns: dns.unwrap_or_default(),
            }),
            // Any non-"static" mode is dhcp, matching the Python `else` branch.
            Some(_) | None => Parsed::Cmd(Command::EthDhcp),
        },
        Ok(NetCommand::ModemConfig {
            apn,
            cap_gb,
            enabled,
        }) => Parsed::Cmd(Command::ModemConfig {
            apn,
            cap_gb,
            enabled,
        }),
        Ok(NetCommand::ModemStatus {}) => Parsed::Cmd(Command::ModemStatus),
        Ok(NetCommand::ShareUplink { enabled }) => match enabled {
            Some(enabled) => Parsed::Cmd(Command::ShareUplink { enabled }),
            None => Parsed::Reply(json!({"ok": false, "error": "E_MISSING_ENABLED"})),
        },
        Err(e) => Parsed::Reply(e.reply()),
    }
}
