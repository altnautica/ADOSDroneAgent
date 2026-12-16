//! The public plugin registry: the update source for the daily auto-update
//! check and the base of the revocation list fetch.
//!
//! The registry is an anonymous read API (`GET {base}/v1/plugins/<id>`,
//! `GET {base}/v1/revoked.json`). The base is `plugins.registry_url` in the
//! agent config. Nothing identifying the node is sent, and both loops run
//! whenever the registry answers on the network; an offline node simply skips
//! the cycle.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::archive::ARCHIVE_MAX_BYTES;
use crate::auto_update::{latest_version_row, UpdateSource, VersionRow};
use crate::download::{fetch_capped, tls_config, verify_sha256, HttpDownloadSource};

pub mod revocations;

/// Bound on one registry query.
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(30);

/// Bound on the reachability probe before a cycle.
const REACH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct PluginsSlice {
    registry_url: String,
}

/// The configured registry base (`plugins.registry_url`, the schema default
/// when unset). A config that cannot be read is logged by the loader and
/// reads as no registry, so both loops stay idle rather than guess.
pub fn configured_base() -> String {
    configured_base_from(&ados_protocol::paths::config_path())
}

/// [`configured_base`] from an explicit config file.
pub fn configured_base_from(config_yaml: &std::path::Path) -> String {
    ados_config::schema::load_slice::<PluginsSlice>(config_yaml, "/plugins")
        .map(|s| s.registry_url.trim().trim_end_matches('/').to_string())
        .unwrap_or_default()
}

/// The registry URL for one plugin, or `None` for an id that is not a plain
/// registry id (the id becomes a path segment, so nothing may escape it).
pub fn plugin_url(base: &str, plugin_id: &str) -> Option<String> {
    let plain = !plugin_id.is_empty()
        && plugin_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    plain.then(|| format!("{}/v1/plugins/{plugin_id}", base.trim_end_matches('/')))
}

/// Whether the registry host accepts a TCP connection: the "online" gate both
/// loops take before a cycle. Blocking (DNS + connect), bounded by
/// [`REACH_TIMEOUT`] per resolved address.
pub fn reachable(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return false;
    };
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|addr| TcpStream::connect_timeout(&addr, REACH_TIMEOUT).is_ok())
}

/// The auto-update engine's transport over the public registry.
pub struct RegistryUpdateSource {
    base: String,
    client: reqwest::blocking::Client,
    download: HttpDownloadSource,
}

impl RegistryUpdateSource {
    /// A source for the registry at `base` (empty: never ready).
    pub fn new(base: String) -> Self {
        let client = reqwest::blocking::Client::builder()
            .use_preconfigured_tls(tls_config())
            .timeout(REGISTRY_TIMEOUT)
            .build()
            .expect("reqwest blocking client builds with the rustls config");
        RegistryUpdateSource {
            base,
            client,
            download: HttpDownloadSource::new(),
        }
    }
}

impl UpdateSource for RegistryUpdateSource {
    fn ready(&self) -> bool {
        !self.base.is_empty() && reachable(&self.base)
    }

    fn latest(&self, plugin_id: &str) -> Result<Option<VersionRow>, String> {
        let url = plugin_url(&self.base, plugin_id)
            .ok_or_else(|| format!("plugin id {plugin_id:?} is not a registry id"))?;
        let resp = self
            .client
            .get(&url)
            .send()
            .map_err(|e| format!("registry query failed: {e}"))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("registry query answered HTTP {}", resp.status()));
        }
        let body = resp
            .text()
            .map_err(|e| format!("registry payload unreadable: {e}"))?;
        let payload: Value =
            serde_json::from_str(&body).map_err(|e| format!("registry payload unreadable: {e}"))?;
        latest_version_row(&payload)
    }

    fn download(&self, url: &str, sha256: &str) -> Result<Vec<u8>, String> {
        let body =
            fetch_capped(&self.download, url, ARCHIVE_MAX_BYTES).map_err(|e| e.to_string())?;
        verify_sha256(&body, Some(sha256)).map_err(|e| e.to_string())?;
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registry_id_becomes_one_path_segment() {
        assert_eq!(
            plugin_url("https://registry.example.com/", "com.example.thermal").as_deref(),
            Some("https://registry.example.com/v1/plugins/com.example.thermal")
        );
    }

    #[test]
    fn an_id_that_could_leave_its_segment_is_refused() {
        for id in ["", "../admin", "a/b", "a?b=1", "a#b", "a b", "a%2F"] {
            assert_eq!(plugin_url("https://r.example.com", id), None, "{id}");
        }
    }

    #[test]
    fn the_registry_base_comes_from_config_with_the_schema_default() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        std::fs::write(&cfg, "agent:\n  name: n\n").unwrap();
        assert_eq!(
            configured_base_from(&cfg),
            "https://registry.altnautica.com"
        );
        std::fs::write(
            &cfg,
            "plugins:\n  registry_url: https://mirror.example.com/\n",
        )
        .unwrap();
        assert_eq!(configured_base_from(&cfg), "https://mirror.example.com");
    }

    #[test]
    fn an_unparseable_base_is_never_reachable() {
        assert!(!reachable("not a url"));
        assert!(!reachable(""));
    }
}
