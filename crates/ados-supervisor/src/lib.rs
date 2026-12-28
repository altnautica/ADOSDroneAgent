//! `ados-supervisor`: service orchestration for the ADOS Drone Agent.
//!
//! Owns the decision of *when* to start/stop/restart each managed unit and
//! *which* units run for the active profile and role. The host process manager
//! (systemd on Linux, launchd on macOS) owns the running processes (restart,
//! supervision, watchdog); this binary issues lifecycle verbs through the
//! [`process_manager`] backend and never spawns a service itself.

pub mod auto_pair;
pub mod aux_status;
pub mod bind;
pub mod box_identity;
pub mod config;
#[cfg(unix)]
#[cfg(unix)]
pub mod daemon;
pub mod fc_state;
pub mod fleet_join;
pub mod hardware;
pub mod hotplug;
pub mod janitor;
pub mod lifecycle;
pub mod mac_pin;
pub mod mgmt_failover;
pub mod mgmt_link_guardian;
pub mod oscmd;
pub mod pair_proof;
pub mod process_manager;
pub mod profile_switch;
pub mod reg_reconciler;
pub mod registry;
pub mod role;
pub mod role_persist;
pub mod rtl_modprobe;
pub mod service_memory;
pub mod sleep_guard;
pub mod tailscale_status;
pub mod usb_rehome;
#[cfg(unix)]
pub mod video_cmd;
pub mod wifi_powersave;
pub mod wifi_selfheal;
pub mod work_proof;
