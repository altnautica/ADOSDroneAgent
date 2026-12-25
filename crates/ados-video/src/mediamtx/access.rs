//! Who may use the media server: the credentials of one start, the permission
//! table they render to, and the readers a changed credential locks out.

use std::net::SocketAddr;

use ados_protocol::mediamtx_api::{ApiKey, API_USER};
use ados_protocol::rtsp_read::{RtspReadKey, RTSP_READ_USER};
use serde::Serialize;

/// The passwords one mediamtx takes.
#[derive(Clone)]
pub struct Credentials {
    /// The control API's, minted for this start.
    pub api: ApiKey,
    /// The LAN RTSP reader's, from the node's pairing. `None` (the node is not
    /// paired) serves RTSP to this machine alone.
    pub rtsp_read: Option<RtspReadKey>,
}

/// One `authInternalUsers` entry: who (`any` = no credential) may do what,
/// from which source addresses (empty = any address).
#[derive(Serialize)]
pub(super) struct AuthInternalUser {
    user: String,
    pass: String,
    ips: Vec<String>,
    permissions: Vec<AuthPermission>,
}

#[derive(Serialize)]
struct AuthPermission {
    action: String,
}

/// Source addresses mediamtx treats as on-box.
const LOOPBACK_SOURCES: [&str; 2] = ["127.0.0.1", "::1"];

/// The permission table. Upstream's default lets any address publish, which
/// would let a LAN peer push its own stream onto `main` and evict the encoder.
/// Publishing and playback are therefore loopback-only. The control API is
/// loopback-only AND takes the per-start password: it can set hooks that run
/// shell commands, and any web page open on this machine is a loopback caller.
/// Reading is free on loopback, where the agent's credentialed front and its
/// own consumers read. The RTSP listener is the one listener a LAN peer can
/// dial (an offload node pulls the live feed from it), and there it takes the
/// read password derived from the node's pairing; an unpaired node has no such
/// entry, so every LAN read is refused.
pub(super) fn auth_internal_users(credentials: &Credentials) -> Vec<AuthInternalUser> {
    let entry = |user: &str, pass: &str, ips: &[&str], actions: &[&str]| AuthInternalUser {
        user: user.to_string(),
        pass: pass.to_string(),
        ips: ips.iter().map(|ip| (*ip).to_string()).collect(),
        permissions: actions
            .iter()
            .map(|a| AuthPermission {
                action: (*a).to_string(),
            })
            .collect(),
    };
    let mut users = vec![
        entry(
            API_USER,
            credentials.api.secret(),
            &LOOPBACK_SOURCES,
            &["api", "metrics", "pprof"],
        ),
        entry(
            "any",
            "",
            &LOOPBACK_SOURCES,
            &["publish", "read", "playback"],
        ),
    ];
    if let Some(key) = &credentials.rtsp_read {
        users.push(entry(RTSP_READ_USER, key.secret(), &[], &["read"]));
    }
    users
}

/// A rendered `mediamtx.yml` with its permission table replaced. mediamtx
/// reloads a changed table in place, without dropping a session, only while
/// nothing else in the file changed.
pub(super) fn with_credentials(yaml: &str, credentials: &Credentials) -> std::io::Result<String> {
    let mut doc: serde_norway::Mapping =
        serde_norway::from_str(yaml).map_err(std::io::Error::other)?;
    let users =
        serde_norway::to_value(auth_internal_users(credentials)).map_err(std::io::Error::other)?;
    doc.insert("authInternalUsers".into(), users);
    serde_norway::to_string(&doc).map_err(std::io::Error::other)
}

/// The ids in a control-API RTSP session list that read from another machine.
pub(super) fn lan_readers(sessions: &serde_json::Value) -> Vec<String> {
    let on_box = |s: &serde_json::Value| {
        s["remoteAddr"]
            .as_str()
            .and_then(|a| a.parse::<SocketAddr>().ok())
            .is_some_and(|a| a.ip().to_canonical().is_loopback())
    };
    sessions["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["state"] == "read" && !on_box(s))
        .filter_map(|s| s["id"].as_str().map(str::to_string))
        .collect()
}
