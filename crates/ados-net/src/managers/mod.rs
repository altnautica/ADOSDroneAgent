//! Hardware managers for the ground-station profile.
//!
//! The ethernet, wifi-client, and modem managers implement the
//! [`crate::router::UplinkManager`] trait so the router can probe them as
//! uplinks. The hostapd manager owns the LAN-side AP (not an uplink) and the
//! usb-gadget manager owns the OTG tether netdev. The modem manager is the
//! cellular (`wwan0`) uplink: D-Bus-first via ModemManager1, AT fallback
//! delegated to Python; HW-gated and disabled by default.

pub mod ap_guard;
pub mod ethernet;
pub mod hostapd;
pub mod modem;
pub mod modem_at;
pub mod usb_gadget;
pub mod wifi_client;

pub use ap_guard::{ApGuardDecision, SetupApGuard};
pub use ethernet::EthernetManager;
pub use hostapd::{
    build_ssid, honoured_ssid, resolve_channel, resolve_ssid, short_id, validate_ap_settings,
    HostapdManager, AP_SSID_PREFIX, DEFAULT_AP_CHANNEL,
};
pub use modem::{
    apn_for_imsi, desired_modem_session, validate_apn, ModemConfig, ModemManager, ModemMode,
    ModemSession, ModemStatus,
};
pub use usb_gadget::UsbGadgetManager;
pub use wifi_client::{ClientConfig, WifiClientManager};
