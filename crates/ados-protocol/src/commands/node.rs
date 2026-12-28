//! The command sockets every node profile may serve.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::command_set;

command_set! {
    /// `supervisor.sock`: the bind session and the ground-station role.
    SupervisorCommand, tag = "op" {
        /// Run a bind session; the reply is the finished session.
        "start_bind" => StartBind {
            /// `drone` or `gs`.
            role: String,
            peer_device_id: String,
            /// Who asked.
            source: String,
            /// The fleet the bind joins, with its slot or not at all.
            fleet_id: u16,
            fleet_slot: u8,
            /// Ground station only: replace the fleet's radio key, which cuts off
            /// every drone paired before. Left out, the key it holds is kept.
            rekey: bool,
        },
        /// The latest bind session.
        "bind_status" => BindStatus {},
        /// Abort the bind session in flight.
        "cancel_bind" => CancelBind {},
        /// Move the ground station to a role.
        "set_role" => SetRole {
            /// `direct`, `relay` or `receiver`.
            role: String,
            /// Why, for the role event.
            reason: String,
        },
    }
}

command_set! {
    /// `video-cmd.sock`: the declared camera list.
    VideoSourceCommand, tag = "op" {
        /// A plugin declares its feeds.
        "video.source.set" => SourceSet { owner: String, cameras: Value },
        /// The operator edits the cameras.
        "video.cameras.set" => CamerasSet { cameras: Value },
    }
}

command_set! {
    /// `video-encoder.sock`: the encoder's tier.
    EncoderCommand, tag = "op" {
        /// The applied state.
        "video.encoder.get" => Get {},
        /// Select the base tier.
        "video.encoder.tier.set" => TierSet {
            /// `thumb`, `low`, `grid` or `main`.
            tier: String,
        },
        /// Create or renew a holder's lease on a tier.
        "video.encoder.lease.set" => LeaseSet {
            holder: String,
            /// `thumb`, `low`, `grid` or `main`.
            tier: String,
            ttl_s: u64,
            /// The claim is on what the long-range radio carries.
            radio: bool,
        },
        /// Release a lease.
        "video.encoder.lease.release" => LeaseRelease { holder: String },
        /// Clamp the bitrate; without a value the clamp is cleared.
        "video.encoder.ceiling.set" => CeilingSet { bitrate_kbps: u32 },
    }
}

command_set! {
    /// `wifi-cmd.sock`: the network managers.
    NetCommand, tag = "op" {
        /// Join a Wi-Fi network.
        "wifi_join" => WifiJoin {
            ssid: String,
            passphrase: String,
            /// Join even though the access point is up.
            force: bool,
        },
        /// Delete a saved Wi-Fi profile.
        "wifi_forget" => WifiForget { name: String },
        /// Leave the joined Wi-Fi network.
        "wifi_leave" => WifiLeave {},
        /// The station radio's state.
        "wifi_status" => WifiStatus {},
        /// Scan for networks.
        "wifi_scan" => WifiScan {},
        /// Whether a saved profile joins on its own.
        "wifi_autoconnect" => WifiAutoconnect { name: String, enabled: bool },
        /// Apply the saved access point settings now and wait for the result; a
        /// passphrase replaces the current one.
        "ap_config" => ApConfig { passphrase: String },
        /// Reconfigure the Ethernet IPv4 profile.
        "eth_config" => EthConfig {
            /// `static` or `dhcp`; `static` needs the addresses.
            mode: String,
            ip: String,
            gateway: String,
            dns: Vec<String>,
        },
        /// Persist the cellular modem settings; fields left out keep their value.
        "modem_config" => ModemConfig { apn: String, cap_gb: f64, enabled: bool },
        /// The modem's state and data usage.
        "modem_status" => ModemStatus {},
        /// Share the active uplink with the clients.
        "share_uplink" => ShareUplink { enabled: bool },
    }
}

/// The logical level a GPIO line is driven to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpioLevel {
    /// Drive the line low (0).
    Low,
    /// Drive the line high (1).
    High,
}

impl GpioLevel {
    /// The 0/1 line value this level writes.
    pub fn value(self) -> u8 {
        match self {
            GpioLevel::Low => 0,
            GpioLevel::High => 1,
        }
    }
}

command_set! {
    /// `gpio-cmd.sock`: the GPIO output lines.
    GpioCommand, tag = "op" {
        /// Drive a line.
        "set" => Set {
            /// The GPIO chip; the first one when left out.
            chip: u32,
            pin: u32,
            level: GpioLevel,
        },
        /// Sound a bounded beep pattern. The pattern fields are wide: the
        /// service clamps a value out of range instead of refusing it.
        "beep" => Beep {
            /// The GPIO chip; the first one when left out.
            chip: u32,
            pin: u32,
            freq_hz: i64,
            duty_pct: i64,
            on_ms: i64,
            off_ms: i64,
            cycles: i64,
        },
        /// The driven lines.
        "status" => Status {},
    }
}

command_set! {
    /// `gnss-cmd.sock`: the RTK base mode.
    GnssCommand, tag = "cmd" {
        /// Set the base mode.
        "set_base" => SetBase {
            /// `{"mode": "off" | "survey" | "fixed", ...}`.
            base: Value,
        },
    }
}
