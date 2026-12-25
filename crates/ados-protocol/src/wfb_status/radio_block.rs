//! The status `radio` block projected from a WFB status view.

use serde::Serialize;

use super::*;
use crate::radio_adapters::RadioAdapterReport;

/// The RSSI sentinel the link-quality monitor seeds before the first real sample.
/// Treated as "no reading yet" so the radio block reports `null` for it.
pub const RSSI_SENTINEL: f64 = -100.0;

/// The width the kernel radio path always runs, MHz: its writer reports none.
const KERNEL_WIDTH_MHZ: i64 = 20;

/// The `radio` block of `GET /api/status/full`, one shape from either end of
/// the link. Every field is always present; `null` means nothing measured or
/// reported it, never a default. With no status view at all, `state` is
/// `absent` and every other field is null.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RadioBlock {
    /// The link state. The writer's own word is forwarded even when this build
    /// does not know it, so a reader can show it instead of guessing.
    #[cfg_attr(feature = "schema", schemars(with = "LinkState"))]
    pub state: String,
    pub iface: Option<String>,
    pub driver: Option<String>,
    /// The channel the interface is on now.
    pub channel: Option<i64>,
    pub freq_mhz: Option<i64>,
    pub bandwidth_mhz: Option<i64>,
    /// The rendezvous channel both ends start on.
    pub home_channel: Option<i64>,
    /// The band of the live channel: `u-nii-1` or `u-nii-3`.
    pub band: Option<String>,
    pub tx_power_dbm: Option<i64>,
    pub tx_power_max_dbm: Option<i64>,
    pub topology: Option<String>,
    pub rssi_dbm: Option<f64>,
    pub snr_db: Option<f64>,
    pub noise_dbm: Option<f64>,
    pub bitrate_kbps: Option<i64>,
    pub fec_recovered: Option<i64>,
    pub fec_lost: Option<i64>,
    pub packets_lost: Option<i64>,
    pub packets_all: Option<i64>,
    pub decrypt_errors: Option<i64>,
    pub loss_percent: Option<f64>,
    /// Why the link carries nothing: `deaf`, `no_peer`, `mis_keyed`, `jammed`,
    /// `searching`, or `healthy`.
    pub link_diag: Option<String>,
    pub mcs_index: Option<i64>,
    /// The top rung the adaptive ladder may climb to.
    pub mcs_ladder_cap: Option<i64>,
    pub fec_k: Option<i64>,
    pub fec_n: Option<i64>,
    pub link_preset: Option<String>,
    pub adaptive_bitrate_enabled: Option<bool>,
    pub recommended_tier_idx: Option<i64>,
    pub recommended_tier_name: Option<String>,
    pub recommended_bitrate_kbps: Option<i64>,
    pub reg_posture: Option<RegPosture>,
    /// The country `regPosture` pins.
    pub pinned_region: Option<String>,
    /// The regulatory domain in force on the host.
    pub reg_domain: Option<String>,
    pub reg_verified: Option<bool>,
    /// Bytes are leaving the transmitter now. Null on an end that does not
    /// measure its transmitter (a ground station).
    pub tx_active: Option<bool>,
    /// Monitor mode was set and read back. Null on the userspace path, which
    /// has none.
    pub monitor_active: Option<bool>,
    /// The hop supervisor: `idle`, `searching`, `locked` or `hopping`.
    pub hop_state: Option<String>,
    pub rx_silent_seconds: Option<f64>,
    pub rx_zombie_kills: Option<i64>,
    pub valid_rx_packets_per_s: Option<f64>,
    pub acquire_state: Option<String>,
    /// A verified return signal was heard.
    pub channel_locked: Option<bool>,
    /// The transmit counter advances while no return signal was heard.
    pub rf_unverified: Option<bool>,
    pub reacquire_kills: Option<i64>,
    pub paired: bool,
    pub paired_with_device_id: Option<String>,
    pub paired_at: Option<String>,
    pub public_key_fingerprint: Option<String>,
    pub auto_pair_enabled: Option<bool>,
    pub tx_video_stalled: Option<bool>,
    pub tx_video_stall_kills: Option<i64>,
    pub tx_video_recvq_bytes: Option<i64>,
    pub tx_zombie_kills: Option<i64>,
    pub tx_bytes_per_s: Option<f64>,
    pub restart_count: Option<i64>,
    pub adapter_chipset: Option<String>,
    pub adapter_injection_ok: Option<bool>,
    pub adapter_usb_speed_mbps: Option<i64>,
    pub adapter_usb_degraded: Option<bool>,
    pub phy_muted: Option<bool>,
    /// The radio path: `kernel` or `userspace`.
    pub backend: Option<String>,
    /// The widths the peer advertised, bit 0..4 = 5/10/20/40/80 MHz.
    pub peer_widths: Option<i64>,
    /// Every adapter of a ground station's receive set; empty on a drone.
    pub adapters: Vec<RadioAdapterReport>,
}

/// Shape the `radio` block from a WFB status view, or the no-radio block when
/// there is no view. The kernel driver's name is read from sysfs.
pub fn build_radio_block(wfb_status: Option<&Map<String, Value>>) -> RadioBlock {
    let driver = wfb_status
        .and_then(|s| text(s, "interface"))
        .and_then(|iface| detect_radio_driver_name(&iface));
    radio_block_with_driver(wfb_status, driver)
}

/// The pure core of [`build_radio_block`]: `driver` is the resolved kernel
/// driver name of the transmit interface.
pub fn radio_block_with_driver(
    wfb_status: Option<&Map<String, Value>>,
    driver: Option<String>,
) -> RadioBlock {
    let Some(s) = wfb_status else {
        return RadioBlock {
            state: LinkState::Absent.as_str().to_string(),
            ..RadioBlock::default()
        };
    };

    let channel = positive(s, "actual_channel");
    let backend = text(s, "backend");
    let adapter_injection_ok = flag(s, "adapter_injection_ok");
    let reg_posture: Option<RegPosture> = parsed(s, "reg_posture");

    RadioBlock {
        state: text(s, "state").unwrap_or_else(|| LinkState::Absent.as_str().to_string()),
        iface: text(s, "interface"),
        driver,
        channel,
        freq_mhz: channel.and_then(get_channel).map(|c| c.frequency_mhz),
        bandwidth_mhz: channel.map(|_| positive(s, "width_mhz").unwrap_or(KERNEL_WIDTH_MHZ)),
        home_channel: positive(s, "rendezvous_channel"),
        band: channel.and_then(channel_band).map(str::to_string),
        tx_power_dbm: integer(s, "tx_power_dbm"),
        tx_power_max_dbm: integer(s, "tx_power_max_dbm"),
        topology: text(s, "topology"),
        rssi_dbm: number(s, "rssi_dbm").filter(|v| *v != RSSI_SENTINEL),
        snr_db: number(s, "snr_db"),
        noise_dbm: number(s, "noise_dbm"),
        bitrate_kbps: positive(s, "bitrate_kbps"),
        fec_recovered: integer(s, "fec_recovered"),
        fec_lost: integer(s, "fec_failed"),
        packets_lost: integer(s, "packets_lost"),
        packets_all: integer(s, "packets_all"),
        decrypt_errors: integer(s, "decrypt_errors"),
        loss_percent: number(s, "loss_percent"),
        link_diag: text(s, "link_diag"),
        mcs_index: integer(s, "mcs_index"),
        mcs_ladder_cap: integer(s, "mcs_ladder_cap"),
        fec_k: integer(s, "fec_k"),
        fec_n: integer(s, "fec_n"),
        link_preset: text(s, "link_preset"),
        adaptive_bitrate_enabled: flag(s, "adaptive_bitrate_enabled"),
        recommended_tier_idx: integer(s, "recommended_tier_idx"),
        recommended_tier_name: text(s, "recommended_tier_name"),
        recommended_bitrate_kbps: integer(s, "recommended_bitrate_kbps"),
        pinned_region: reg_posture.as_ref().and_then(|p| p.domain.clone()),
        reg_posture,
        reg_domain: text(s, "reg_domain"),
        reg_verified: flag(s, "reg_verified"),
        tx_active: number(s, "tx_bytes_per_s").map(|v| v > 0.0),
        monitor_active: adapter_injection_ok.filter(|_| backend.as_deref() != Some("userspace")),
        hop_state: text(s, "hop_state"),
        rx_silent_seconds: number(s, "rx_silent_seconds"),
        rx_zombie_kills: integer(s, "rx_zombie_kills"),
        valid_rx_packets_per_s: number(s, "valid_rx_packets_per_s"),
        acquire_state: text(s, "acquire_state"),
        channel_locked: flag(s, "channel_locked"),
        rf_unverified: flag(s, "rf_unverified"),
        reacquire_kills: integer(s, "reacquire_kills"),
        paired: flag(s, "paired").unwrap_or(false),
        paired_with_device_id: text(s, "paired_with_device_id"),
        paired_at: text(s, "paired_at"),
        public_key_fingerprint: text(s, "public_key_fingerprint"),
        auto_pair_enabled: flag(s, "auto_pair_enabled"),
        tx_video_stalled: flag(s, "tx_video_stalled"),
        tx_video_stall_kills: integer(s, "tx_video_stall_kills"),
        tx_video_recvq_bytes: integer(s, "tx_video_recvq_bytes"),
        tx_zombie_kills: integer(s, "tx_zombie_kills"),
        tx_bytes_per_s: number(s, "tx_bytes_per_s"),
        restart_count: integer(s, "restart_count"),
        adapter_chipset: text(s, "adapter_chipset"),
        adapter_injection_ok,
        adapter_usb_speed_mbps: integer(s, "adapter_usb_speed_mbps"),
        adapter_usb_degraded: flag(s, "adapter_usb_degraded"),
        phy_muted: flag(s, "phy_muted"),
        backend,
        peer_widths: integer(s, "peer_widths"),
        adapters: parsed(s, "adapters").unwrap_or_default(),
    }
}

/// The operator-facing band of a channel in [`STANDARD_CHANNELS`].
fn channel_band(channel: i64) -> Option<&'static str> {
    let c = get_channel(channel)?;
    Some(if c.frequency_mhz < 5500 {
        "u-nii-1"
    } else {
        "u-nii-3"
    })
}

fn text(s: &Map<String, Value>, key: &str) -> Option<String> {
    s.get(key).and_then(non_empty_string)
}

/// A boolean verdict, or `None` for anything else: the absence of a verdict
/// must never read as a measured `false`.
fn flag(s: &Map<String, Value>, key: &str) -> Option<bool> {
    s.get(key)?.as_bool()
}

fn number(s: &Map<String, Value>, key: &str) -> Option<f64> {
    s.get(key)?.as_f64()
}

fn integer(s: &Map<String, Value>, key: &str) -> Option<i64> {
    s.get(key).and_then(json_to_i64)
}

/// An integer whose `0` means "none yet" (a channel, a width, a bitrate).
fn positive(s: &Map<String, Value>, key: &str) -> Option<i64> {
    integer(s, key).filter(|v| *v > 0)
}

fn parsed<T: serde::de::DeserializeOwned>(s: &Map<String, Value>, key: &str) -> Option<T> {
    serde_json::from_value(s.get(key)?.clone()).ok()
}

/// Best-effort kernel driver name for the WFB monitor interface, read from
/// `/sys/class/net/<iface>/device/uevent`'s `DRIVER=` line. `None` for an
/// unreadable file.
fn detect_radio_driver_name(interface: &str) -> Option<String> {
    let path = Path::new("/sys/class/net")
        .join(interface)
        .join("device")
        .join("uevent");
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .filter_map(|line| line.strip_prefix("DRIVER="))
        .map(str::trim)
        .find(|name| !name.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests;
