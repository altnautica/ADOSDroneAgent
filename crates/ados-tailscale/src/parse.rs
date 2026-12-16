//! Parsers for the `tailscale` CLI's output: `version`, `status --json`,
//! `serve status --json` and the JSON event stream of `up --json`.

use std::net::IpAddr;

use serde::Deserialize;
use serde_json::Value;

use crate::{ServeMode, ServeState, CONTROL_PORT, PROXY_PROTOCOL_PORT};

/// The first Tailscale release whose `serve` forwards a PROXY protocol header.
pub(crate) const PROXY_PROTOCOL_MIN: (u32, u32) = (1, 90);

/// What `tailscale status --json` says about this node.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct DaemonState {
    pub backend_state: Option<String>,
    pub auth_url: Option<String>,
    pub dns_name: Option<String>,
    pub tailnet: Option<String>,
    pub ips: Vec<IpAddr>,
    pub https_available: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StatusDoc {
    backend_state: Option<String>,
    #[serde(rename = "AuthURL")]
    auth_url: Option<String>,
    #[serde(rename = "Self")]
    this: Option<SelfDoc>,
    current_tailnet: Option<TailnetDoc>,
    cert_domains: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SelfDoc {
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "TailscaleIPs")]
    tailscale_ips: Option<Vec<IpAddr>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TailnetDoc {
    #[serde(rename = "MagicDNSSuffix")]
    magic_dns_suffix: Option<String>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty())
}

/// Parse `tailscale status --json`. `None` when the text is not that document.
pub(crate) fn parse_status(json: &str) -> Option<DaemonState> {
    let doc: StatusDoc = serde_json::from_str(json).ok()?;
    let this = doc.this;
    Some(DaemonState {
        backend_state: non_empty(doc.backend_state),
        auth_url: non_empty(doc.auth_url),
        dns_name: non_empty(this.as_ref().and_then(|s| s.dns_name.clone())),
        tailnet: non_empty(doc.current_tailnet.and_then(|t| t.magic_dns_suffix)),
        ips: this.and_then(|s| s.tailscale_ips).unwrap_or_default(),
        https_available: doc.cert_domains.is_some_and(|d| !d.is_empty()),
    })
}

/// Parse `tailscale serve status --json` into this node's publish state: on
/// only when port 443 serves the control front in one of the two modes, so a
/// port-443 handler the operator set up for something else is not mistaken
/// for the agent's publish.
pub(crate) fn parse_serve(json: &str, dns_name: Option<&str>) -> ServeState {
    let Ok(doc) = serde_json::from_str::<Value>(json) else {
        return ServeState::default();
    };
    let Some(handler) = doc.pointer("/TCP/443") else {
        return ServeState::default();
    };
    let proxy_target = format!("127.0.0.1:{PROXY_PROTOCOL_PORT}");
    let http_target = format!("http://127.0.0.1:{CONTROL_PORT}");
    let mode = if handler.get("TCPForward").and_then(Value::as_str) == Some(proxy_target.as_str()) {
        Some(ServeMode::ProxyProtocol)
    } else if handler.get("HTTPS").and_then(Value::as_bool) == Some(true)
        && web_root_proxies_to(&doc, &http_target)
    {
        Some(ServeMode::Http)
    } else {
        None
    };
    ServeState {
        enabled: mode.is_some(),
        url: mode.and(dns_name).map(|d| format!("https://{d}")),
        mode,
    }
}

/// Whether some `Web.<host>:443` entry proxies `/` to `target`.
fn web_root_proxies_to(doc: &Value, target: &str) -> bool {
    doc.get("Web")
        .and_then(Value::as_object)
        .is_some_and(|web| {
            web.iter().any(|(host, site)| {
                host.ends_with(":443")
                    && site.pointer("/Handlers/~1/Proxy").and_then(Value::as_str) == Some(target)
            })
        })
}

/// The `(major, minor)` of a `tailscale version` first line (`1.106.6`,
/// `1.107.0-t0123abcd`).
pub(crate) fn parse_version(line: &str) -> Option<(u32, u32)> {
    let mut parts = line.trim().split(['.', '-']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// The publish mode a Tailscale version supports: PROXY protocol from 1.90,
/// plain HTTP before (and when the version is unknown).
pub(crate) fn publish_mode_for(version: Option<&str>) -> ServeMode {
    match version.and_then(parse_version) {
        Some(v) if v >= PROXY_PROTOCOL_MIN => ServeMode::ProxyProtocol,
        _ => ServeMode::Http,
    }
}

/// What `tailscale up --json` has reported so far.
#[derive(Debug, PartialEq)]
pub(crate) enum UpEvent {
    /// A login is needed at this link.
    Login(String),
    /// The node is connected.
    Running,
}

/// Scan the `tailscale up --json` output in `buf` from `*start` for the first
/// object carrying a login link or a `Running` backend state, advancing
/// `*start` past every complete object read. Text that is not JSON is skipped;
/// an object cut off at the end of `buf` is left for the next call.
pub(crate) fn scan_up_events(buf: &[u8], start: &mut usize) -> Option<UpEvent> {
    while *start < buf.len() {
        let Some(open) = buf[*start..].iter().position(|b| *b == b'{') else {
            *start = buf.len();
            return None;
        };
        let at = *start + open;
        let mut stream = serde_json::Deserializer::from_slice(&buf[at..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(value)) => {
                *start = at + stream.byte_offset();
                let auth = value.get("AuthURL").and_then(Value::as_str).unwrap_or("");
                if !auth.is_empty() {
                    return Some(UpEvent::Login(auth.to_string()));
                }
                if value.get("BackendState").and_then(Value::as_str) == Some("Running") {
                    return Some(UpEvent::Running);
                }
            }
            Some(Err(e)) if e.is_eof() => {
                *start = at;
                return None;
            }
            Some(Err(_)) => *start = at + 1,
            None => return None,
        }
    }
    None
}
