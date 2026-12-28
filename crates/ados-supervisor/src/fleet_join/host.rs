//! The join on a real node.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ados_link_model::config::{fleet_identity_error, FleetIdentity};
use ados_net::managers::wifi_client::fleet::FleetNetwork;
use ados_net::TokioCmdRunner;
use ados_protocol::fleet_join::{rewrite_hosts_body, JoinFile, JoinRadio};
use ados_protocol::logd::emitter::EventEmitter;
use ados_protocol::netif;
use ados_protocol::relay_ticket;
use async_trait::async_trait;

use super::JoinHost;
use crate::bind::orchestrator::BindOrchestrator;
use crate::oscmd::run_status;

/// How long one read of the vehicle state may take.
const STATE_TIMEOUT: Duration = Duration::from_secs(1);

/// The node this supervisor runs on.
pub struct SystemHost {
    control_sock: PathBuf,
    network: FleetNetwork,
    events: EventEmitter,
    bind: Arc<BindOrchestrator>,
}

impl SystemHost {
    /// `control_sock` is the control plane's, which owns the config; `bind` owns
    /// the radio key.
    pub fn new(control_sock: PathBuf, bind: Arc<BindOrchestrator>) -> Self {
        Self {
            control_sock,
            network: FleetNetwork::new(Arc::new(TokioCmdRunner)),
            events: EventEmitter::new("ados-supervisor"),
            bind,
        }
    }
}

#[async_trait]
impl JoinHost for SystemHost {
    fn device_id(&self) -> String {
        ados_protocol::identity::device_id(None)
    }

    fn hostname(&self) -> String {
        ados_protocol::reach::system_hostname().unwrap_or_default()
    }

    async fn set_hostname(&self, name: &str) {
        rename_host(name).await;
    }

    async fn save_network(&self, file: &JoinFile) -> Result<(), String> {
        let no_wifi = || "This drone has no Wi-Fi adapter that can join a network.".to_string();
        let iface = netif::station_interface().ok_or_else(no_wifi)?;
        let driver = netif::list_wireless()
            .into_iter()
            .find(|w| w.name == iface)
            .map(|w| w.driver)
            .ok_or_else(no_wifi)?;
        self.network.save(&file.ssid, &file.psk, &driver).await
    }

    async fn write_config(&self, key: &str, value: serde_json::Value) -> Result<(), String> {
        crate::role_persist::put_config(&self.control_sock, key, value).await
    }

    async fn apply_country(&self) {
        crate::reg_reconciler::reconcile_global_domain(&self.events).await;
    }

    fn address_toward(&self, gs_addr: Ipv4Addr) -> Option<Ipv4Addr> {
        ados_protocol::fleet_join::address_toward(gs_addr)
    }

    fn link_epoch(&self) -> Option<u64> {
        let iface = netif::station_interface()?;
        let path = Path::new("/sys/class/net").join(iface);
        let count = std::fs::read_to_string(path.join("carrier_changes")).ok()?;
        count.trim().parse().ok()
    }

    async fn settle_on(&self, bssid: &str) -> bool {
        let same = |other: &Option<String>| {
            other
                .as_deref()
                .is_some_and(|other| other.eq_ignore_ascii_case(bssid))
        };
        if !same(&self.network.pinned_bssid().await) {
            if let Err(e) = self.network.pin(bssid).await {
                tracing::warn!(error = %e, bssid, "fleet_wifi_pin_failed");
                return false;
            }
        }
        let current = self.network.current_bssid().await;
        if same(&current) {
            return true;
        }
        if !link_may_drop().await {
            return false;
        }
        self.network.move_to_pinned(current.as_deref()).await;
        true
    }

    async fn install_radio(&self, gs_device_id: &str, slot: u8, radio: &JoinRadio) -> bool {
        let fleet = FleetIdentity {
            fleet_id: radio.fleet_id,
            fleet_slot: slot,
        };
        let usable = fleet_identity_error(fleet.fleet_id, fleet.fleet_slot, false).is_none();
        let Some(key) = radio.key().filter(|_| usable) else {
            tracing::warn!(gs_device_id, ?radio, "fleet_radio_setup_unusable");
            return true;
        };
        if self.bind.holds_fleet_key(&key, fleet, radio.channel) {
            return hold_secret(radio).await;
        }
        // Without an adapter there is no radio unit to start on the key; the
        // next check after one is plugged in installs it.
        if !crate::hardware::has_wfb_adapter() {
            return false;
        }
        if self.bind.holds_radio_key() && !link_may_drop().await {
            return false;
        }
        let installed = self
            .bind
            .install_fleet_key(&key, gs_device_id, fleet, radio.channel);
        match installed.await {
            Ok(()) => hold_secret(radio).await,
            Err(e) => {
                tracing::warn!(error = %e, "fleet_radio_key_install_failed");
                false
            }
        }
    }
}

/// Keep the secret the station signs its radio calls with. One from another
/// station goes: this node's radio is on this one's key now.
async fn hold_secret(radio: &JoinRadio) -> bool {
    let Some(secret) = radio.relay_secret.clone() else {
        return true;
    };
    let kept = tokio::task::spawn_blocking(move || {
        relay_ticket::replace_secret(Path::new(relay_ticket::RELAY_SECRET_PATH), &secret)
    });
    match kept.await.unwrap_or_else(|e| Err(std::io::Error::other(e))) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, "fleet_relay_secret_not_kept");
            false
        }
    }
}

/// Whether this drone may lose one of its links for a moment now.
async fn link_may_drop() -> bool {
    let sock = ados_protocol::paths::state_sock();
    let state = ados_protocol::armed::read_state_snapshot(&sock, STATE_TIMEOUT).await;
    ados_protocol::armed::link_may_drop(state)
}

/// Name this host `name`, in `/etc/hosts` and on the network too.
pub async fn rename_host(name: &str) {
    if !run_status("hostnamectl", &["set-hostname", name]).await {
        tracing::warn!(name, "host_rename_failed");
        return;
    }
    let hosts = Path::new("/etc/hosts");
    if let Ok(current) = std::fs::read_to_string(hosts) {
        let body = rewrite_hosts_body(&current, name);
        if let Err(e) = ados_protocol::sidecar::write_durable(hosts, body.as_bytes()) {
            tracing::warn!(error = %e, "host_rename_hosts_write_failed");
        }
    }
    // It announces the name it started with.
    run_status("systemctl", &["try-restart", "avahi-daemon.service"]).await;
    tracing::info!(name, "host_rename_set");
}
