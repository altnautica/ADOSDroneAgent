//! Filesystem paths used by the uplink matrix.
//!
//! The persistent config files the uplink router reads and writes live under
//! `/etc/ados`. Runtime files resolve under the run dir through
//! `ados_protocol::paths`, so an `ADOS_RUN_DIR` override moves them together
//! with every other service's.

use std::path::{Path, PathBuf};

/// Persisted uplink priority list (`GS_UPLINK_JSON`). Owner-written JSON
/// `{"priority": [...]}`.
pub const GS_UPLINK_JSON: &str = "/etc/ados/ground-station-uplink.json";

/// `usb0` carrier sysfs path. The USB-tether check reads this when no
/// dedicated manager is wired.
pub const USB0_CARRIER: &str = "/sys/class/net/usb0/carrier";

/// hostapd config (`HOSTAPD_CONF_PATH`), written 0600.
pub const HOSTAPD_CONF_PATH: &str = "/etc/ados/hostapd-gs.conf";

/// AP dnsmasq config (`DNSMASQ_CONF_PATH`), written 0644.
pub const DNSMASQ_CONF_PATH: &str = "/etc/ados/dnsmasq-gs.conf";

/// AP passphrase file (`AP_PASSPHRASE_PATH`), written 0600 + trailing newline.
pub const AP_PASSPHRASE_PATH: &str = "/etc/ados/ap-passphrase";

/// Cellular modem config sidecar (`GS_MODEM_JSON`). Owner-written JSON
/// `{"apn":..,"cap_gb":..,"enabled":..}`.
pub const GS_MODEM_JSON: &str = "/etc/ados/ground-station-modem.json";

/// Build the canonical `GS_UPLINK_JSON` path.
pub fn gs_uplink_json() -> &'static Path {
    Path::new(GS_UPLINK_JSON)
}

/// Active-uplink sentinel. The mesh gateway-election path reads this by
/// `.is_file()` to decide whether a node can advertise itself as a cloud
/// gateway, so the router unlinks it when no uplink is viable. We additionally
/// write a JSON body for richer consumers.
pub fn uplink_active_flag() -> PathBuf {
    ados_protocol::paths::run_path("uplink-active")
}

/// USB-gadget dnsmasq runtime config.
pub fn dnsmasq_usb0_conf() -> PathBuf {
    ados_protocol::paths::run_path("dnsmasq-usb0.conf")
}

/// USB-gadget dnsmasq pid file.
pub fn dnsmasq_usb0_pid() -> PathBuf {
    ados_protocol::paths::run_path("dnsmasq-usb0.pid")
}

/// AP-was-enabled handoff flag. The wifi-client manager writes it when it stops
/// the AP to take `wlan0` for a station connection and clears it on `leave`, so
/// its presence means a client join owns the radio. The setup-AP guard reads it
/// (by `.exists()`) to avoid racing the join/leave path.
pub fn ap_was_enabled_flag() -> PathBuf {
    ados_protocol::paths::run_path("ap-was-enabled")
}
