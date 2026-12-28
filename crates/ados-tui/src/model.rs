//! Dashboard data model: extract the fields the terminal dashboard renders from
//! the `/api/v1/setup/status` JSON.
//!
//! Everything the UI shows is a typed field pulled straight out of the payload,
//! so the screen only ever renders values that are actually present. No metric
//! is synthesised. The health verdict and the reach-ordering live here so they
//! can be unit-tested without a terminal.

use serde_json::Value;

/// A single advertised way to reach the agent.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessUrl {
    pub label: String,
    pub url: String,
    /// The kind of endpoint: `setup`, `api`, `mission_control`, `video`,
    /// `mavlink`, or `remote`.
    pub kind: String,
    pub primary: bool,
}

/// One openable link in the Links panel: a full URL, its primacy, and whether
/// it points at the (remotely useless) loopback.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkRow {
    pub url: String,
    pub primary: bool,
    pub loopback: bool,
}

/// A titled group of links, e.g. `Console` or `Ground control`.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkGroup {
    pub title: &'static str,
    /// A one-line description of what this group's links are for (empty = none).
    pub desc: &'static str,
    pub rows: Vec<LinkRow>,
}

/// A setup-wizard step with its raw state (e.g. `complete`, `needs_action`).
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub label: String,
    pub state: String,
    /// A human-readable description of the step, or why it needs action. Empty
    /// when the agent advertised none.
    pub detail: String,
}

/// The overall one-word health verdict, computed only from verified inputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Healthy,
    Degraded,
    Setup,
}

/// The flight-controller link state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FcLink {
    /// Transport open and a fresh HEARTBEAT — the gated "connected" truth.
    Connected,
    /// An MSP flight controller (Betaflight/iNav) identified by its USB
    /// descriptor: attached + recognised, but MAVLink telemetry does not apply.
    Msp,
    /// Transport open but no HEARTBEAT decoded (wrong baud, or a booting FC).
    PortOpen,
    /// No FC link.
    Down,
}

impl Health {
    /// The status glyph shown before the word.
    pub fn dot(self) -> &'static str {
        match self {
            Health::Healthy => "●",
            Health::Degraded => "▲",
            Health::Setup => "●",
        }
    }

    /// The verdict word.
    pub fn label(self) -> &'static str {
        match self {
            Health::Healthy => "HEALTHY",
            Health::Degraded => "DEGRADED",
            Health::Setup => "SETUP",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dashboard {
    pub version: String,
    pub device_name: String,
    pub profile: String,
    /// What kind of machine this is (`appliance` / `personal`), from
    /// `/api/status`. Empty until the first status poll lands, which renders as
    /// nothing rather than a guess.
    pub host_kind: String,
    pub paired: bool,
    pub access_urls: Vec<AccessUrl>,
    /// The Links panel groups, derived once from the advertised URLs when the
    /// model is built rather than on every rendered frame.
    pub links: Vec<LinkGroup>,

    pub steps: Vec<Step>,
    pub has_steps: bool,
    pub steps_all_complete: bool,

    pub mavlink_connected: bool,
    pub mavlink_tcp_url: Option<String>,
    pub mavlink_ws_url: Option<String>,
    pub mavlink_public_ws_url: Option<String>,
    pub fc_port: Option<String>,
    pub fc_baud: Option<i64>,
    // Richer FC-link truth, merged from the native `/api/status` route when it
    // is reachable (absent → the `mavlink_connected` gated boolean stands).
    pub transport_open: Option<bool>,
    pub mavlink_alive: Option<bool>,
    pub fc_link_hint: Option<String>,
    /// FC firmware family from the USB descriptor (`betaflight`/`inav`), merged
    /// from `/api/status`; drives the MSP badge.
    pub fc_variant: Option<String>,
    /// The canonical FC firmware family (`ardupilot`/`px4`/`betaflight`/`inav`),
    /// merged from `/api/status`; names ArduPilot vs PX4 for a MAVLink FC, which
    /// `fc_variant` cannot. `None` when the family is unknown / unverified.
    pub fc_firmware: Option<String>,

    pub video_state: String,
    pub video_viewer: Option<String>,

    /// The Cloudflare tunnel state from the setup status (`running`,
    /// `stopped`, `error`, `disabled`).
    pub remote_status: String,
    /// The Tailscale state from `/api/status.remote_access.tailscale`
    /// (`absent`, `needs_login`, `waiting_approval`, `running`); empty until
    /// the native status route answers.
    pub tailscale_state: String,
    /// The node's HTTPS address on the tailnet while the publish is on.
    pub tailscale_url: Option<String>,
    pub hotspot: String,
    /// The access point's passphrase, read off the box.
    ///
    /// Shown because it is now generated per unit rather than being one
    /// published default on every box: this and the installer's closing card
    /// are how an operator learns it at all. Empty when the hotspot is off or
    /// the file is unreadable — never a placeholder, since a wrong passphrase
    /// is indistinguishable from a broken radio to the person typing it.
    pub hotspot_passphrase: String,

    pub mode: Option<String>,
    pub armed: Option<bool>,
    pub battery: Option<f64>,
    pub gps_fix: Option<String>,
    pub satellites: Option<i64>,
    pub alt: Option<f64>,

    /// Units that should be up, and how many of them are (see
    /// [`Dashboard::merge_services`]). Both 0 until `/api/status/full` answers.
    pub services_running: usize,
    pub services_total: usize,
    /// The first unit that should be up and is not, with its state in words
    /// (`ados-video restarting`).
    pub first_down: Option<String>,
    pub next_action: String,
    /// Percent of on-board storage used (`/api/status/full`
    /// `health.disk_percent`, a ground station's `system.disk_pct`).
    pub storage_pct: Option<f64>,
    /// A delivered fleet slot and the radio restart it is owed
    /// (`/api/status/full` `radioFleetApply`).
    pub fleet_apply: Option<fleet_apply::FleetApply>,
    /// Where this drone stands with its ground station (`/api/status/full`
    /// `fleetJoin`); `None` with neither a join file nor a fleet.
    pub fleet_join: Option<fleet_join::FleetJoin>,

    /// `hub.connected` / `fc.connected` from `/api/v1/sensors` (`None` when the
    /// route was not polled, absent, or the block is not configured).
    pub hub_connected: Option<bool>,
    pub sensors_fc_connected: Option<bool>,
    /// Each camera's state from `/api/v1/sensors` `health.cameras`; empty
    /// when the route was not polled or carries no health.
    pub camera_health: Vec<sensor_health::CameraHealth>,
    /// The per-profile panel row (see [`Dashboard::merge_profile`]); empty when
    /// the profile has none or no route answered.
    pub profile_row: Vec<RowLine>,
    /// Hardware-check item counts per state (`ok`, `warning`, `missing`, …),
    /// from setup `hardware_check.items`; `None` until the check reports.
    pub hardware_counts: Option<Vec<(String, usize)>>,
}

/// Map a setup-step state to its display label.
pub fn state_label(value: &str) -> String {
    match value {
        "complete" => "ready".to_string(),
        "needs_action" => "needs action".to_string(),
        other => other.replace('_', " "),
    }
}

pub mod autonomy;
pub mod base_alerts;
pub mod fleet;
pub mod fleet_apply;
pub mod fleet_join;
pub mod flight_state;
pub mod mission_stall;
pub mod nav_source;
pub mod pilot_alerts;
pub mod preflight;
pub mod route_check;
pub mod sensor_health;
pub mod skill_detail;
pub mod spec_text;
pub mod swarm_stop;
mod urls;
use urls::*;
mod from_status;
mod profile;
mod reach;
pub use profile::{present, Level, ProfileRoutes, RouteSet, RowLine, CAPTURE_STATE_PATH};
pub mod link;
mod profile_gs;
#[cfg(test)]
pub(crate) mod profile_tests;
pub mod ring;
mod services;
pub mod vehicle;

/// A reachable host used to project per-host service URLs (mDNS name or LAN IP).
struct HostRef {
    host: String,
    primary: bool,
}

/// A MAVLink `GPS_FIX_TYPE` integer as a short human label: the one fix-word
/// table for every panel that names a fix (the GPS panel, the Overview and
/// the Autonomy block's Odometry row). The cockpit spec carries no fix-word
/// table to read instead.
pub fn fix_label(fix_type: i64) -> String {
    match fix_type {
        0 => "no GPS",
        1 => "no fix",
        2 => "2D",
        3 => "3D",
        4 => "DGPS",
        5 => "RTK float",
        6 => "RTK fixed",
        7 => "static",
        8 => "PPP",
        _ => "unknown",
    }
    .to_string()
}

impl Dashboard {
    /// Merge the richer FC-link truth from the native `/api/status` route. The
    /// setup-status `mavlink.connected` is the gated boolean; the transport-open-
    /// but-silent distinction lives here. Best-effort: called only when the
    /// route was reachable this poll.
    pub fn merge_fc_status(&mut self, status: &Value) {
        self.host_kind = opt_str(status, "host_kind").unwrap_or_default();
        self.transport_open = status.get("transportOpen").and_then(Value::as_bool);
        self.mavlink_alive = status.get("mavlinkAlive").and_then(Value::as_bool);
        self.fc_link_hint = status
            .get("fcLinkHint")
            .and_then(Value::as_str)
            .filter(|h| !h.is_empty() && *h != "none")
            .map(str::to_string);
        self.fc_variant = opt_str(status, "fcVariant");
        // The canonical family; drop the honest `unknown` sentinel so the label
        // helper falls back to a generic "FC" rather than naming "Unknown".
        self.fc_firmware = opt_str(status, "fcFirmware").filter(|f| f != "unknown");
        let tailscale = status
            .get("remote_access")
            .and_then(|r| r.get("tailscale"))
            .cloned()
            .unwrap_or(Value::Null);
        self.tailscale_state = s(&tailscale, "state", "");
        self.tailscale_url = opt_str(&tailscale, "url");
        // Fall back to /api/status port/baud only when setup-status lacked them.
        if self.fc_port.is_none() {
            self.fc_port = opt_str(status, "fc_port");
        }
        if self.fc_baud.is_none() {
            self.fc_baud = status
                .get("fc_baud")
                .and_then(Value::as_i64)
                .filter(|b| *b > 0);
        }
    }

    /// The FC-link state: the gated `connected` truth, refined by the
    /// `/api/status` transport/heartbeat split into a "port open · no MAVLink"
    /// case when that detail is available.
    pub fn fc_link(&self) -> FcLink {
        if self.mavlink_connected {
            FcLink::Connected
        } else if self.fc_variant.is_some() {
            // An MSP FC identified by its USB descriptor: attached + recognised
            // (it never sends a MAVLink heartbeat), so not a "not connected".
            FcLink::Msp
        } else if self.transport_open == Some(true) && self.mavlink_alive == Some(false) {
            FcLink::PortOpen
        } else {
            FcLink::Down
        }
    }

    /// The display name of the identified FC firmware family, e.g. `ArduPilot`
    /// / `PX4` / `Betaflight` / `iNav`. `None` when the family is unknown, so a
    /// caller falls back to a generic label rather than naming a guess.
    pub fn fc_family_label(&self) -> Option<String> {
        self.fc_firmware.as_deref().and_then(|f| match f {
            "ardupilot" => Some("ArduPilot".to_string()),
            "px4" => Some("PX4".to_string()),
            "betaflight" => Some("Betaflight".to_string()),
            "inav" => Some("iNav".to_string()),
            _ => None,
        })
    }

    /// The display label for an identified MSP FC, e.g. `Betaflight` / `iNav`.
    pub fn fc_variant_label(&self) -> Option<String> {
        self.fc_variant.as_deref().map(|v| match v {
            "betaflight" => "Betaflight".to_string(),
            "inav" => "iNav".to_string(),
            other => {
                let mut c = other.chars();
                match c.next() {
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    None => other.to_string(),
                }
            }
        })
    }

    /// A full, actionable link-hint sentence for the FC sub-line, expanded from
    /// the router's short token (`no_heartbeat` / `msp_detected`) so the operator
    /// knows what to check. An unknown token degrades to its spaced form.
    pub fn fc_hint(&self) -> Option<String> {
        self.fc_link_hint.as_ref().map(|h| match h.as_str() {
            "no_heartbeat" => {
                "Serial device found but no MAVLink heartbeat — check the FC baud rate, power, and wiring."
                    .to_string()
            }
            "msp_detected" => {
                // MSP is the native, terminal protocol for Betaflight/iNav — a
                // valid link, not a misconfiguration to fix.
                "Flight controller speaking MSP (Betaflight/iNav) — a valid native link.".to_string()
            }
            other => other.replace('_', " "),
        })
    }

    /// The FC serial detail, e.g. `ttyS0 · 921600`, when a port is known.
    pub fn fc_endpoint(&self) -> Option<String> {
        let port = self.fc_port.as_ref()?;
        Some(match self.fc_baud {
            Some(baud) => format!("{port} · {baud}"),
            None => port.clone(),
        })
    }

    /// The overall health verdict, from verified inputs only.
    pub fn health(&self) -> Health {
        let services_all_running =
            self.services_total > 0 && self.services_running == self.services_total;
        let services_failed =
            self.services_total > 0 && self.services_running < self.services_total;
        let is_ground_station = self.profile == "ground_station";
        // An identified MSP FC is a live link even though it never sends the
        // MAVLink heartbeat `mavlink_connected` gates on. A visor counts its
        // sensor hub or its FC (from `/api/v1/sensors`) as the live link.
        let visor_link = self.profile == "visor"
            && (self.hub_connected == Some(true) || self.sensors_fc_connected == Some(true));
        let fc_ok = matches!(self.fc_link(), FcLink::Connected | FcLink::Msp)
            || is_ground_station
            || visor_link;
        let configured = self.paired || (self.has_steps && self.steps_all_complete);

        if services_failed {
            Health::Degraded
        } else if configured && !fc_ok {
            // A set-up drone that has lost its flight controller.
            Health::Degraded
        } else if services_all_running && configured && fc_ok {
            Health::Healthy
        } else {
            Health::Setup
        }
    }

    /// The pairing / link mode used for the verdict sub-line.
    fn link_mode(&self) -> &'static str {
        let remote = self.remote_status.as_str();
        if self.tailscale_state == "running" {
            "tailscale"
        } else if !matches!(remote, "" | "disabled" | "off" | "stopped" | "unknown") {
            "cloudflare"
        } else {
            "local mode"
        }
    }

    /// The Tailscale line for the Link panel: `running · <url>`, the bare
    /// state, or `off` when Tailscale is absent or unreported.
    pub fn tailscale_line(&self) -> String {
        match (self.tailscale_state.as_str(), &self.tailscale_url) {
            ("running", Some(url)) => format!("running · {url}"),
            ("" | "absent", _) => "off".to_string(),
            ("needs_login", _) => "not connected".to_string(),
            ("waiting_approval", _) => "waiting approval".to_string(),
            (state, _) => state.to_string(),
        }
    }

    /// The dim sub-line under the verdict, e.g. `paired · local mode`.
    pub fn status_summary(&self) -> String {
        let pairing = if self.paired { "paired" } else { "not paired" };
        format!("{pairing} · {}", self.link_mode())
    }
}

/// How many polled samples the trend sparklines retain.
pub const HISTORY_CAP: usize = 30;

/// A small ring buffer of verified telemetry values for the trend sparklines.
/// A value is recorded only when it is actually present in the payload, so the
/// trend is always real data.
#[derive(Debug, Clone, Default)]
pub struct History {
    pub battery: Vec<f64>,
    pub alt: Vec<f64>,
}

fn push_cap(buffer: &mut Vec<f64>, value: f64) {
    buffer.push(value);
    if buffer.len() > HISTORY_CAP {
        let overflow = buffer.len() - HISTORY_CAP;
        buffer.drain(0..overflow);
    }
}

impl History {
    /// Record the present telemetry values from one poll.
    pub fn record(&mut self, dash: &Dashboard) {
        if let Some(battery) = dash.battery {
            push_cap(&mut self.battery, battery);
        }
        if let Some(alt) = dash.alt {
            push_cap(&mut self.alt, alt);
        }
    }
}

#[cfg(test)]
mod tests;
