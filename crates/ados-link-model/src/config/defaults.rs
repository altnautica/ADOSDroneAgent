//! The `video.wfb` field defaults: what an absent key resolves to, shared by
//! `serde` and `WfbConfig::default`.

use super::{DEFAULT_FLEET_ID, ROLE_ENDPOINT};

pub(super) fn default_channel() -> u8 {
    149
}
/// Default fleet ([`DEFAULT_FLEET_ID`]).
pub(super) fn default_fleet_id() -> u16 {
    DEFAULT_FLEET_ID
}
pub(super) fn default_band() -> String {
    "u-nii-3".to_string()
}
// Regulatory domain applied (iw reg set) before monitor-mode bring-up.
// Permits the home channel (149 / 5745 MHz, U-NII-3, non-DFS) at usable TX
// power; the kernel's startup domain can otherwise forbid 5745 and cap TX
// to the -100 dBm "not permitted" sentinel. Operators override per region.
pub(super) fn default_reg_domain() -> Option<String> {
    Some("US".to_string())
}
pub(super) fn default_hop_period() -> u32 {
    60
}
pub(super) fn default_hop_loss_threshold() -> f32 {
    10.0
}
pub(super) fn default_hop_rssi_threshold() -> f32 {
    -75.0
}
pub(super) fn default_mcs_index() -> u8 {
    1
}
/// Default cap on the adaptive MCS ladder's top rung. Mirrors
/// [`crate::mcs::DEFAULT_LADDER_MAX_MCS`]; kept as a `serde` default fn so
/// an absent YAML key resolves the same way an absent field does in `Default`.
pub(super) fn default_adaptive_mcs_max() -> u8 {
    crate::mcs::DEFAULT_LADDER_MAX_MCS
}
pub(super) fn default_fec_k() -> u8 {
    8
}
pub(super) fn default_fec_n() -> u8 {
    12
}
pub(super) fn default_tx_power_dbm() -> i8 {
    5
}
pub(super) fn default_tx_power_max_dbm() -> i8 {
    15
}
pub(super) fn default_topology() -> String {
    "host_vbus".to_string()
}
pub(super) fn default_true() -> bool {
    true
}
pub(super) fn default_link_preset() -> String {
    "conservative".to_string()
}
// Fail-closed regulatory gate: when the wanted domain cannot be verified the
// radio refuses to bring up monitor mode / set a channel rather than running on
// a band the active domain forbids (the silent power-cap class). An operator
// with an EEPROM-locked dongle in a lab can set this false to revert to the old
// best-effort behaviour.
pub(super) fn default_reg_gate_strict() -> bool {
    true
}
// Auxiliary stream radio-ports. The data plane owns radio_id 0 (UDP 5600), the
// control plane radio_id 1 (UDP 5803 tx / 5810 rx). The auxiliary pair takes
// radio_id 2/3 on UDP 5602 (tx ingress) / 5603 (rx re-emit) so it can never
// collide with the data or control planes on the shared adapter.
pub(super) fn default_aux_enable() -> bool {
    true
}
// Delegated to the shared reader every consumer of the lane resolves through,
// so the radio and the processes that feed it cannot drift apart on a default.
pub(super) fn default_aux_tx_port() -> u16 {
    ados_config::aux_ports::DEFAULT_AUX_TX_PORT
}
pub(super) fn default_aux_rx_port() -> u16 {
    ados_config::aux_ports::DEFAULT_AUX_RX_PORT
}
// The auxiliary channel is a low-rate application pipe between nodes, so it
// defaults to the lightest valid Reed-Solomon ratio (k=1, n=2) — the same trio
// the control plane uses — rather than the heavier video FEC.
pub(super) fn default_aux_fec_k() -> u8 {
    1
}
pub(super) fn default_aux_fec_n() -> u8 {
    2
}

pub(super) fn default_role() -> String {
    ROLE_ENDPOINT.to_owned()
}

pub(super) fn default_adapter() -> String {
    "auto".to_owned()
}

pub(super) fn default_width_mhz() -> u8 {
    20
}

pub(super) fn default_hop_mode() -> String {
    "coordinated".to_owned()
}

pub(super) fn default_hop_set() -> Vec<u8> {
    vec![149, 157, 165]
}

pub(super) fn default_hop_slot_ms() -> u16 {
    20
}
