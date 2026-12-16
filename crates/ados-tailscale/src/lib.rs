//! Tailscale on an ADOS node.
//!
//! Remote reach for a node is the operator's own tailnet. This crate drives the
//! `tailscale` CLI on the node: it reads the state ([`status`]), installs
//! Tailscale with its official script ([`install`]), logs the node in
//! ([`connect`], returning the login link or taking an auth key), publishes the
//! control front over HTTPS on the tailnet ([`set_https`]) and logs it out
//! ([`logout`]). The state travels between processes in the `tailscale-status`
//! sidecar ([`sidecar`]).
//!
//! The HTTPS publish has two modes. On Tailscale 1.90 and newer the tailnet
//! terminates TLS and forwards the raw connection to a loopback listener with a
//! PROXY protocol v2 header, so the control front still sees the real tailnet
//! peer ([`ServeMode::ProxyProtocol`]). Older releases proxy HTTP to the front's
//! own port instead ([`ServeMode::Http`]).
//!
//! Every command is bounded, and an auth key is handed to `tailscale up`
//! through a private file rather than its command line; it is never logged.

use std::net::IpAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

mod cli;
mod install;
mod parse;
pub mod sidecar;

pub use cli::{connect, logout, set_https, status};
pub use install::{install, install_job};

/// The sidecar and status schema version.
pub const STATUS_SCHEMA: u32 = 1;

/// The loopback port the PROXY-protocol HTTPS publish forwards to.
pub const PROXY_PROTOCOL_PORT: u16 = 8443;

/// The control front's port, the target of the plain-HTTP publish.
pub const CONTROL_PORT: u16 = 8080;

/// Where an operator turns on HTTPS certificates for their tailnet.
pub const HTTPS_ADMIN_URL: &str = "https://login.tailscale.com/admin/dns";

/// Tailscale's state on this node, as the remote-access API and the
/// `tailscale-status` sidecar carry it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TailscaleStatus {
    /// The status schema version, currently 1.
    pub schema: u32,
    /// Whether the `tailscale` CLI is on this node.
    pub installed: bool,
    /// The Tailscale version, e.g. `1.106.6`.
    pub version: Option<String>,
    /// The daemon's backend state (`NoState`, `NeedsLogin`,
    /// `NeedsMachineAuth`, `Stopped`, `Starting`, `Running`); null when the
    /// daemon does not answer.
    pub backend_state: Option<String>,
    /// The login link while a login is pending.
    pub auth_url: Option<String>,
    /// This node's MagicDNS name, without the trailing dot.
    pub dns_name: Option<String>,
    /// The tailnet's MagicDNS suffix.
    pub tailnet: Option<String>,
    /// This node's tailnet addresses.
    #[schemars(with = "Vec<String>")]
    pub ips: Vec<IpAddr>,
    /// Whether the tailnet issues HTTPS certificates to this node.
    pub https_available: bool,
    /// The HTTPS publish.
    pub serve: ServeState,
    /// The install job this process ran, if any.
    pub install_job: Option<InstallJob>,
    /// When this state was read, unix milliseconds.
    pub updated_at_ms: u64,
}

/// The HTTPS publish of the control front on the tailnet.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ServeState {
    /// Whether the control front is published on port 443 of the tailnet name.
    pub enabled: bool,
    /// The published address, `https://<node>.<tailnet>`.
    pub url: Option<String>,
    /// How it is published.
    pub mode: Option<ServeMode>,
}

/// How the control front is published over HTTPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ServeMode {
    /// TLS terminated by Tailscale, the connection forwarded to the loopback
    /// PROXY-protocol listener with the real peer address.
    ProxyProtocol,
    /// TLS terminated by Tailscale, HTTP proxied to the control front.
    Http,
}

/// The Tailscale install job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct InstallJob {
    pub state: InstallState,
    /// The last lines of the install log, oldest first.
    pub log_tail: Vec<String>,
}

/// Where the install job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    Running,
    Failed,
    Done,
}

/// The one-word Tailscale state the agent status carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TailscaleState {
    /// Tailscale is not installed.
    Absent,
    /// Installed but not logged in (or the daemon is stopped).
    NeedsLogin,
    /// Logged in and connected to the tailnet.
    Running,
    /// Logged in, waiting for the tailnet admin to approve the node.
    WaitingApproval,
}

/// The Tailscale summary on `GET /api/status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TailscaleSummary {
    pub state: TailscaleState,
    /// The HTTPS address while the publish is on.
    pub url: Option<String>,
}

impl TailscaleStatus {
    /// The one-word state: not installed is `absent`, `NeedsMachineAuth` is
    /// `waiting_approval`, `Running` is `running`, anything else `needs_login`.
    pub fn state(&self) -> TailscaleState {
        if !self.installed {
            return TailscaleState::Absent;
        }
        match self.backend_state.as_deref() {
            Some("Running") => TailscaleState::Running,
            Some("NeedsMachineAuth") => TailscaleState::WaitingApproval,
            _ => TailscaleState::NeedsLogin,
        }
    }

    /// Whether the node is connected to its tailnet.
    pub fn is_running(&self) -> bool {
        self.state() == TailscaleState::Running
    }

    /// The summary the agent status carries.
    pub fn summary(&self) -> TailscaleSummary {
        TailscaleSummary {
            state: self.state(),
            url: self.serve.enabled.then(|| self.serve.url.clone()).flatten(),
        }
    }
}

/// Why a Tailscale action did not run.
#[derive(Debug, thiserror::Error)]
pub enum TailscaleError {
    #[error("Tailscale is not installed on this node")]
    NotInstalled,
    #[error("Tailscale is already installed on this node")]
    AlreadyInstalled,
    #[error("a Tailscale install is already running")]
    InstallRunning,
    #[error("this node is not connected to its tailnet")]
    NotConnected,
    #[error("HTTPS certificates are not enabled in this tailnet")]
    HttpsNotEnabled,
    #[error("{0}")]
    Command(String),
}

/// The tailnet host name for a node called `agent_name`: lowercase, letters,
/// digits and single dashes only, at most 63 characters. A name with nothing
/// usable left falls back to `ados-<first 8 of device_id>`.
pub fn hostname_for(agent_name: &str, device_id: &str) -> String {
    let mut out = String::with_capacity(agent_name.len());
    for c in agent_name.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else {
            '-'
        };
        if c == '-' && (out.is_empty() || out.ends_with('-')) {
            continue;
        }
        out.push(c);
    }
    out.truncate(63);
    while out.ends_with('-') {
        out.pop();
    }
    if !out.is_empty() {
        return out;
    }
    let id: String = device_id
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .take(8)
        .collect();
    if id.is_empty() {
        "ados".to_string()
    } else {
        format!("ados-{id}")
    }
}

/// Unix milliseconds now.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
