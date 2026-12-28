//! Host-scoped policy: whether this agent may be reached from the network.
//!
//! One rule, one reader, because two services have to agree on it: the control
//! front (which picks its bind scope) and the ground media server (which decides
//! whether to advertise interface host candidates). A disagreement would leave a
//! media server offering a reach the control front does not answer on.
//!
//! The host kind itself is not here: it lives in `/etc/ados/host.conf`
//! ([`ados_protocol::host_kind`]), because it describes the machine rather than a
//! preference. Only `host.share_on_lan` is a config key, and it is read once per
//! service start: a change restarts both listeners rather than asking them to
//! re-bind live.

use std::path::Path;

use serde::Deserialize;

use crate::schema::load_slice;

/// The `host:` config section.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
pub struct HostConfig {
    /// Let phones and tablets on this network reach a ground station running on
    /// this computer. Off (the default) means only this computer can.
    #[serde(default)]
    pub share_on_lan: bool,
}

/// Whether this host may be reached from the local network: an appliance always,
/// a personal computer only when `share_on_lan` is on.
///
/// The one function every bind-scope decision calls, so the control front and
/// the media server can never disagree about whether this node is shared.
pub fn reachable_on_lan(config_path: &Path) -> bool {
    let kind = ados_protocol::host_kind::read_host_kind();
    if !kind.is_personal() {
        return true;
    }
    shared_on_lan(config_path)
}

/// `host.share_on_lan` in the config file at `config_path`, read afresh. One that
/// cannot be read is not shared.
pub fn shared_on_lan(config_path: &Path) -> bool {
    load_slice::<HostConfig>(config_path, "/host").is_ok_and(|host| host.share_on_lan)
}

/// [`reachable_on_lan`] for the canonical config path.
pub fn reachable_on_lan_now() -> bool {
    reachable_on_lan(&ados_protocol::paths::config_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_not_shared() {
        // Off is the safe side: an unreadable or absent section must never widen
        // a laptop's exposure.
        assert!(!HostConfig::default().share_on_lan);
    }

    #[test]
    fn only_the_flag_in_its_own_section_shares_the_computer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        assert!(!shared_on_lan(&path), "no file");
        for (text, shared) in [
            ("host:\n  share_on_lan: true\n", true),
            ("host:\n  share_on_lan: false\n", false),
            ("share_on_lan: true\n", false),
            ("agent:\n  name: base\n", false),
            ("host: [not a map\n", false),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(shared_on_lan(&path), shared, "{text}");
        }
    }
}
