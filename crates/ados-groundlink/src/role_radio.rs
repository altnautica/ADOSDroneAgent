//! The drone-facing radio of the relay and receiver roles.
//!
//! Both bring their adapters up exactly as the direct role does (the
//! regulatory gate, monitor mode, TX power and the rendezvous channel), since a
//! forwarder left on whatever channel the driver last used hears the drone only
//! by luck. The adapter with the `mesh` role is left to the mesh carrier.

use ados_link_model::config::WfbConfig;
use serde_json::json;

use crate::adapter_plan::{self, Resolution};
use crate::mesh_events;
use crate::wfb_rx::WfbRxManager;

/// The resolved drone-facing adapters of one role.
pub struct RoleRadio {
    manager: WfbRxManager,
    /// The role name the adapter events carry.
    side: &'static str,
}

impl RoleRadio {
    /// Find the adapters, or `None` when no drone-facing one is usable.
    /// `report` emits the adapter event (the first failure of a run only, so a
    /// fixed-interval retry does not flood the event log).
    pub async fn resolve(side: &'static str, report: bool) -> Option<Self> {
        let config = WfbConfig::load_from(&ados_protocol::paths::config_path());
        let pin = config.interface.clone();
        let manager = WfbRxManager::new(config);
        let mut radio = Self { manager, side };
        let resolution = adapter_plan::resolve(radio.manager.radio().as_ref(), &pin, true).await;
        match resolution {
            Resolution::Ready(plan) => {
                radio.manager.set_plan(&plan);
                Some(radio)
            }
            Resolution::NoInjection(sel) => {
                tracing::warn!(side, iface = %sel.ifname, "wfb_role_monitor_mode_failed");
                radio.emit(
                    report,
                    "monitor_mode_failed",
                    format!("Could not put {} into monitor mode.", sel.ifname),
                );
                None
            }
            Resolution::NoAdapter => {
                radio.emit(
                    report,
                    "adapter_not_found",
                    format!("No monitor-capable WFB adapter detected on the {side} node."),
                );
                None
            }
        }
    }

    /// Run the regulatory gate and bring every adapter to receive-ready on the
    /// rendezvous channel. False when the gate refused, which keeps the radio
    /// off the air.
    pub async fn prepare(&mut self, report: bool) -> bool {
        match self.manager.prepare_interfaces().await {
            Ok(()) => true,
            Err(e) => {
                self.emit(
                    report,
                    e.reason_code(),
                    format!(
                        "The regulatory domain does not permit channel {}.",
                        self.manager.rendezvous_channel()
                    ),
                );
                false
            }
        }
    }

    fn emit(&self, report: bool, reason: &str, detail: String) {
        if report {
            mesh_events::emit(
                mesh_events::KIND_WFB_ADAPTER_MISSING,
                json!({ "side": self.side, "reason": reason, "detail": detail }),
            );
        }
    }

    /// The interfaces a forwarder captures on, in detection order.
    pub fn rx_ifaces(&self) -> &[String] {
        self.manager.rx_ifaces()
    }

    /// The adapter left to the mesh carrier.
    pub fn mesh_adapter(&self) -> Option<String> {
        Some(self.manager.plan()?.mesh()?.ifname().to_string())
    }

    /// The channel the radio is on right now; `None` when it cannot be read.
    pub async fn live_channel(&self) -> Option<u8> {
        self.manager
            .radio()
            .setter()
            .live_channel(self.manager.interface())
            .await
    }

    /// Hand every adapter back to the kernel.
    pub async fn release(&self) {
        for iface in self.manager.radio_ifaces() {
            self.manager.radio().release(iface).await;
        }
    }
}
