//! The ground station's `mediamtx.yml`: the fleet's single mediamtx config
//! generator ([`ados_video::mediamtx::mediamtx_config_yaml`]) in its ground
//! profile, with path `main` waiting for the [`super::ingest`] publisher.

use ados_video::mediamtx::{
    mediamtx_config_yaml, ConfigParams, Credentials, MediamtxProfile, MAIN_PATH,
};

/// Render the full ground `mediamtx.yml`, advertising `lan_ips` as WebRTC
/// host-candidate hints. Blocking (the shared renderer walks `/sys/class/net`).
///
/// `loopback_only` renders the form a ground station on somebody's own computer
/// serves when it is not shared: everything binds loopback and no interface
/// candidate is advertised. `credentials` are the passwords the server takes.
pub fn render(lan_ips: &[String], loopback_only: bool, credentials: &Credentials) -> String {
    let streams = [(MAIN_PATH.to_string(), "publisher".to_string())];
    let mut params = ConfigParams::new(MediamtxProfile::Ground, credentials, lan_ips, &streams);
    params.loopback_only = loopback_only;
    mediamtx_config_yaml(&params)
}

#[cfg(test)]
mod tests;
