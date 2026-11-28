//! The auxiliary lane's loopback port pair, resolved from operator config.
//!
//! ## Why this exists
//!
//! Three processes have to agree on these two ports: the radio service that
//! spawns the transmitters and receivers, the MAVLink router that feeds the
//! uplink and consumes the re-emit, and the control surface that dials the
//! uplink for relay-proxy requests. They live in crates that deliberately do
//! not depend on one another, so the ports travelled as matching literals in
//! three files with comments pointing at each other.
//!
//! That is correct at exactly one value. The ports are operator-settable
//! (`video.wfb.aux_tx_port` / `aux_rx_port`), and changing either one moved the
//! radio while leaving the other two writing to the old number — so the uplink
//! stopped carrying anything and nothing anywhere reported an error. The
//! failure looks like a dead radio, which is the most expensive thing it could
//! look like.
//!
//! Every consumer reads the configured value through this one reader, so an
//! operator override moves all three together. A malformed config is an error
//! the caller sees, never a silent fall back to the defaults.

use std::path::Path;

use serde::Deserialize;

/// UDP port the auxiliary transmit ingress reads application frames from.
/// The schema default of `video.wfb.aux_tx_port`.
pub const DEFAULT_AUX_TX_PORT: u16 = 5602;

/// UDP loopback port the auxiliary receiver re-emits decoded frames onto.
/// The schema default of `video.wfb.aux_rx_port`.
pub const DEFAULT_AUX_RX_PORT: u16 = 5603;

/// The resolved pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuxPorts {
    pub tx: u16,
    pub rx: u16,
}

impl Default for AuxPorts {
    fn default() -> Self {
        Self {
            tx: DEFAULT_AUX_TX_PORT,
            rx: DEFAULT_AUX_RX_PORT,
        }
    }
}

#[derive(Deserialize)]
struct WfbPorts {
    aux_tx_port: u16,
    aux_rx_port: u16,
}

impl AuxPorts {
    /// Resolve from the config file at `path` (schema defaults for an absent
    /// file or key).
    ///
    /// Port 0 is an error: it means "any port" to the kernel, which for a fixed
    /// rendezvous between three processes is never what an operator meant and
    /// would bind somewhere none of the others can find.
    pub fn load_from(path: &Path) -> Result<Self, String> {
        let raw: WfbPorts = crate::schema::load_slice(path, "/video/wfb")?;
        let port = |value: u16, key: &str| {
            if value == 0 {
                Err(format!("video.wfb.{key} is 0, which is not a fixed port"))
            } else {
                Ok(value)
            }
        };
        Ok(Self {
            tx: port(raw.aux_tx_port, "aux_tx_port")?,
            rx: port(raw.aux_rx_port, "aux_rx_port")?,
        })
    }

    /// Resolve from the agent's config file.
    pub fn load() -> Result<Self, String> {
        Self::load_from(&ados_protocol::paths::config_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(text: &str) -> Result<AuxPorts, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        AuxPorts::load_from(&path)
    }

    #[test]
    fn defaults_match_the_schema() {
        crate::schema::assert_slice_conforms::<AuxPortsView>("/video/wfb");
        assert_eq!(load(""), Ok(AuxPorts::default()));
    }

    /// The pair as the schema slice names it, for the conformance guard.
    #[derive(serde::Serialize)]
    struct AuxPortsView {
        aux_tx_port: u16,
        aux_rx_port: u16,
    }

    impl Default for AuxPortsView {
        fn default() -> Self {
            Self {
                aux_tx_port: DEFAULT_AUX_TX_PORT,
                aux_rx_port: DEFAULT_AUX_RX_PORT,
            }
        }
    }

    #[test]
    fn an_operator_override_is_honoured() {
        // The regression: this used to move the radio while the router and the
        // control surface kept writing to 5602/5603, so the uplink carried
        // nothing and nothing reported an error.
        let p = load("video:\n  wfb:\n    aux_tx_port: 6002\n    aux_rx_port: 6003\n").unwrap();
        assert_eq!((p.tx, p.rx), (6002, 6003));
    }

    #[test]
    fn one_overridden_port_does_not_disturb_the_other() {
        let p = load("video:\n  wfb:\n    aux_tx_port: 6002\n").unwrap();
        assert_eq!((p.tx, p.rx), (6002, DEFAULT_AUX_RX_PORT));
    }

    #[test]
    fn an_unrelated_config_or_a_missing_file_uses_the_defaults() {
        assert_eq!(
            load("network:\n  hostname: node\n"),
            Ok(AuxPorts::default())
        );
        assert_eq!(
            AuxPorts::load_from(Path::new("/nonexistent/ados/config.yaml")),
            Ok(AuxPorts::default())
        );
    }

    #[test]
    fn malformed_config_and_port_zero_are_errors() {
        assert!(load("video: [this is not a map").is_err());
        assert!(load("video:\n  wfb:\n    aux_tx_port: nope\n").is_err());
        assert!(load("video:\n  wfb:\n    aux_tx_port: 0\n").is_err());
    }
}
