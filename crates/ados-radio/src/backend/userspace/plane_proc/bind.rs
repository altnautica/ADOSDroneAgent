//! The bind tunnel over the radio driver: the userspace stand-in for the
//! wfb-ng `drone_bind` / `gs_bind` profiles. It carries the bind's key
//! transfer as IP over a TUN interface, wire-compatible with a kernel peer:
//! link domain `drone_bind`, keypair `/etc/bind.key`, radio ports `0x7f`
//! (drone transmit) and `0xff` (ground transmit), MCS 1, no STBC or LDPC,
//! 20 MHz, FEC 1/2, on the bind channel `/etc/bind.yaml` names.
//!
//! The radio service is stopped while a bind runs, so this process opens the
//! adapter for transmit and controls it: regulatory, channel and power.

use std::path::Path;

use ados_wfb_engine::{hash_link_domain, RateSel};

/// The bind's link domain, shared by both roles.
pub const BIND_LINK_DOMAIN: &str = "drone_bind";
/// The bind keypair (both halves of a published, well-known pair).
pub const BIND_KEY: &str = "/etc/bind.key";
/// Where the bind channel is configured.
pub const BIND_YAML: &str = "/etc/bind.yaml";
/// The bind channel when `/etc/bind.yaml` does not name one.
pub const DEFAULT_BIND_CHANNEL: u8 = 149;

/// One side of the bind tunnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BindProfile {
    pub ifname: &'static str,
    pub ifaddr: &'static str,
    pub tx_port: u8,
    pub rx_port: u8,
}

pub const DRONE: BindProfile = BindProfile {
    ifname: "drone-bind",
    ifaddr: "10.5.99.2/24",
    tx_port: 0x7f,
    rx_port: 0xff,
};

pub const GROUND: BindProfile = BindProfile {
    ifname: "gs-bind",
    ifaddr: "10.5.99.1/24",
    tx_port: 0xff,
    rx_port: 0x7f,
};

pub fn profile(role: &str) -> Result<BindProfile, String> {
    match role {
        "drone_bind" => Ok(DRONE),
        "gs_bind" => Ok(GROUND),
        other => Err(format!(
            "bind profile must be drone_bind or gs_bind, not {other:?}"
        )),
    }
}

pub fn link_id() -> u32 {
    hash_link_domain(BIND_LINK_DOMAIN)
}

/// Settings every card can decode, so a bind never deadlocks on a feature
/// one side lacks.
pub fn rate() -> RateSel {
    RateSel {
        mcs: 1,
        width_mhz: 20,
        sgi: false,
        ldpc: false,
        stbc: false,
        vht: false,
    }
}

/// The first `wifi_channel:` in `/etc/bind.yaml`'s text.
pub fn bind_channel(yaml: &str) -> Option<u8> {
    yaml.lines()
        .filter_map(|l| l.trim().strip_prefix("wifi_channel:"))
        .find_map(|v| v.trim().parse().ok())
}

pub fn configured_channel() -> u8 {
    std::fs::read_to_string(Path::new(BIND_YAML))
        .ok()
        .and_then(|y| bind_channel(&y))
        .unwrap_or(DEFAULT_BIND_CHANNEL)
}

pub mod bundle;
pub mod exchange;
pub mod ground;
pub mod radio;
pub mod session;

#[cfg(target_os = "linux")]
pub use linux::run;

#[cfg(not(target_os = "linux"))]
pub async fn run(_role: &str) -> Result<(), String> {
    Err("the bind tunnel needs a Linux TUN device".into())
}

#[cfg(target_os = "linux")]
mod linux;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_profiles_mirror_each_other() {
        assert_eq!(
            (DRONE.tx_port, DRONE.rx_port),
            (GROUND.rx_port, GROUND.tx_port)
        );
        assert!(profile("relay").is_err());
    }

    #[test]
    fn the_bind_channel_comes_from_bind_yaml() {
        let yaml = "drone_bind:\n  wifi_channel: 149\n  other: 1\ngs_bind:\n  wifi_channel: 149\n";
        assert_eq!(bind_channel(yaml), Some(149));
        assert_eq!(bind_channel("drone_bind:\n  mcs: 1\n"), None);
    }
}
