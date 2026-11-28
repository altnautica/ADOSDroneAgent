//! The loopback port the config-tunnel service binds for inbound frames
//! (`radio.tunnel.rx_port`), which both plane consumers forward
//! `AuxChannel::ConfigTunnel` frames to.
//!
//! The failure this guards: the tunnel service binds the configured port while
//! both plane consumers keep forwarding to the default, so config frames arrive
//! over the air, decode fine, and land on a port nobody reads, with no error
//! anywhere. All three read the port here.

use std::path::Path;

use serde::Deserialize;

#[derive(Deserialize)]
struct Tunnel {
    rx_port: u16,
}

/// The ingress port from the config file at `path` (the schema default,
/// `ados_protocol::config_tunnel_ingest::DEFAULT_INGRESS_PORT`, for an absent
/// file or key). Port 0 is an error: it
/// means "any port" to the kernel, which for a fixed rendezvous between three
/// processes binds somewhere the others cannot find.
pub fn ingress_port_from(path: &Path) -> Result<u16, String> {
    let tunnel: Tunnel = crate::schema::load_slice(path, "/radio/tunnel")?;
    match tunnel.rx_port {
        0 => Err("radio.tunnel.rx_port is 0, which is not a fixed port".to_string()),
        port => Ok(port),
    }
}

/// [`ingress_port_from`] on the agent's config file.
pub fn ingress_port() -> Result<u16, String> {
    ingress_port_from(&ados_protocol::paths::config_path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::config_tunnel_ingest::DEFAULT_INGRESS_PORT;

    fn port(text: &str) -> Result<u16, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        ingress_port_from(&path)
    }

    #[test]
    fn the_default_port_is_used_when_nothing_is_configured() {
        assert_eq!(port(""), Ok(DEFAULT_INGRESS_PORT));
        assert_eq!(
            port("network:\n  hostname: node\n"),
            Ok(DEFAULT_INGRESS_PORT)
        );
        assert_eq!(
            ingress_port_from(Path::new("/nonexistent/ados/config.yaml")),
            Ok(DEFAULT_INGRESS_PORT)
        );
    }

    #[test]
    fn an_operator_override_is_honoured() {
        assert_eq!(port("radio:\n  tunnel:\n    rx_port: 6001\n"), Ok(6001));
    }

    #[test]
    fn port_zero_and_malformed_config_are_errors() {
        assert!(port("radio:\n  tunnel:\n    rx_port: 0\n").is_err());
        assert!(port("radio: [not a map").is_err());
    }
}
