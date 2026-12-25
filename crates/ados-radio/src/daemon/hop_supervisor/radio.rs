//! The hop supervisor's edges: the control-plane frames it sends and receives,
//! and the radio it retunes and respawns. [`LiveRadio`] is the drone's own
//! (loopback UDP to the wfb control planes, the radio backend, `iw` for the
//! scan and the live-channel read, the run-dir files); the deterministic
//! simulation in `tests/dst` supplies its own, so the supervisor's real
//! decision code runs there unchanged.

use std::collections::BTreeSet;
use std::future::Future;

use ados_protocol::ipc::supervise::bind_until;
use ados_protocol::shutdown::Shutdown;
use async_trait::async_trait;

use crate::backend::DynBackend;
use crate::paths::{run_path, write_sidecar};
use crate::reg_gate::Posture;
use ados_link_model::bind_state::bind_active;
use ados_link_model::config::WfbConfig;
use ados_link_model::hop::{HOP_ACK_PORT, HOP_CONTROL_PORT};
use ados_link_model::keys::wfb_tx_key;

/// The control plane: frames out to the transmit control plane, frames back on
/// the return port.
#[async_trait]
pub trait ControlPlane: Send + Sync + 'static {
    /// A bound return port. Dropping it releases the port.
    type Port: Send + Sync + 'static;

    /// The radio interface, for log fields.
    fn iface(&self) -> &str;

    /// Bind the control-plane return port (`127.0.0.1:5810`). Exclusive: a
    /// second bind fails while a bound port is held.
    async fn bind_return_port(&self) -> std::io::Result<Self::Port>;

    /// Wait for the next frame on `port` and copy it into `buf`.
    async fn recv_return(&self, port: &Self::Port, buf: &mut [u8]) -> std::io::Result<usize>;

    /// Send one control frame to the transmit control plane
    /// (`127.0.0.1:5803`). Best effort: a failed send is the same as a frame
    /// lost on the air.
    async fn send_control(&self, pkt: &[u8]);

    /// The channel the radio is tuned to now, `None` when it cannot be read.
    async fn live_channel(&self) -> Option<u8>;
}

/// The radio the hop supervisor moves: retune, respawn, pick a target, and the
/// facts it gates on.
#[async_trait]
pub trait HopRadio: ControlPlane {
    /// Retune the radio to `channel`, verified: `false` when it did not land.
    async fn set_channel(&self, channel: u8) -> bool;

    /// Kill and respawn the whole radio process group on the channel the radio
    /// is tuned to. `false` when the group did not come back.
    async fn respawn_group(&self) -> bool;

    /// The hop target from `current` (a live scan of the configured band,
    /// filtered by `enabled`); `current` when there is none.
    async fn pick_hop_target(&self, current: u8, enabled: Option<&BTreeSet<u8>>) -> u8;

    /// Put the interface back in monitor mode on `current` if a scan left it
    /// managed.
    async fn restore_monitor_if_needed(&self, current: u8);

    /// Whether a bind session owns the adapter now.
    fn bind_active(&self) -> bool;

    /// Whether this drone holds a transmit key (it is paired).
    fn paired(&self) -> bool;

    /// Write one run-dir sidecar.
    fn write_sidecar(&self, name: &str, value: &serde_json::Value);
}

/// The drone's control plane: loopback UDP to the local wfb control planes.
pub(crate) struct LoopbackControl {
    iface: String,
    /// The send socket; `None` for a receive-only listener.
    send: Option<tokio::net::UdpSocket>,
    /// Where the live channel is read; `None` for a receive-only listener.
    backend: Option<DynBackend>,
}

impl LoopbackControl {
    /// A control plane that sends from a fresh ephemeral socket, or `None` when
    /// `cancel` fires first. A failed bind (fd pressure) is retried until it
    /// succeeds, so hopping, beacons and capability adverts come back on their
    /// own instead of waiting for the next radio respawn. `iface` labels the
    /// radio in logs.
    pub(crate) async fn bind(iface: &str, backend: DynBackend, cancel: &Shutdown) -> Option<Self> {
        Self::bind_with(iface, backend, cancel, || {
            tokio::net::UdpSocket::bind("0.0.0.0:0")
        })
        .await
    }

    /// [`bind`](Self::bind) over an injected socket bind.
    pub(super) async fn bind_with<F, Fut>(
        iface: &str,
        backend: DynBackend,
        cancel: &Shutdown,
        bind: F,
    ) -> Option<Self>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = std::io::Result<tokio::net::UdpSocket>>,
    {
        let mut logged = false;
        let send = bind_until(cancel, bind, |e| {
            if !logged {
                logged = true;
                tracing::warn!(iface, error = %e, "hop_control_socket_bind_failed_retrying");
            }
        })
        .await?;
        Some(Self {
            iface: iface.to_string(),
            send: Some(send),
            backend: Some(backend),
        })
    }

    /// A control plane that only listens on the return port.
    pub(crate) fn receive_only() -> Self {
        Self {
            iface: String::new(),
            send: None,
            backend: None,
        }
    }
}

#[async_trait]
impl ControlPlane for LoopbackControl {
    type Port = tokio::net::UdpSocket;

    fn iface(&self) -> &str {
        &self.iface
    }

    /// Loopback only: the one producer is the rx-control `wfb_rx` re-emitting
    /// on 127.0.0.1, and nothing on the network should be able to post into
    /// this listener.
    async fn bind_return_port(&self) -> std::io::Result<Self::Port> {
        tokio::net::UdpSocket::bind(("127.0.0.1", HOP_ACK_PORT)).await
    }

    async fn recv_return(&self, port: &Self::Port, buf: &mut [u8]) -> std::io::Result<usize> {
        port.recv_from(buf).await.map(|(n, _)| n)
    }

    async fn send_control(&self, pkt: &[u8]) {
        if let Some(sock) = &self.send {
            let _ = sock
                .send_to(pkt, format!("127.0.0.1:{HOP_CONTROL_PORT}"))
                .await;
        }
    }

    async fn live_channel(&self) -> Option<u8> {
        self.backend.as_ref()?.read_info().await.channel
    }
}

/// The drone's radio: the radio backend (retune and plane restart), `iw` on
/// the interface for the scan, the bind sentinel, the transmit key and the
/// run-dir sidecars.
pub(crate) struct LiveRadio {
    pub(crate) control: LoopbackControl,
    pub(crate) cfg: WfbConfig,
    pub(crate) backend: DynBackend,
    /// The operating-region posture every retune runs under.
    pub(crate) region: Posture,
}

#[async_trait]
impl ControlPlane for LiveRadio {
    type Port = tokio::net::UdpSocket;

    fn iface(&self) -> &str {
        self.control.iface()
    }

    async fn bind_return_port(&self) -> std::io::Result<Self::Port> {
        self.control.bind_return_port().await
    }

    async fn recv_return(&self, port: &Self::Port, buf: &mut [u8]) -> std::io::Result<usize> {
        self.control.recv_return(port, buf).await
    }

    async fn send_control(&self, pkt: &[u8]) {
        self.control.send_control(pkt).await
    }

    async fn live_channel(&self) -> Option<u8> {
        self.control.live_channel().await
    }
}

#[async_trait]
impl HopRadio for LiveRadio {
    async fn set_channel(&self, channel: u8) -> bool {
        self.backend.retune(channel, &self.region).await.is_ok()
    }

    /// The group respawn reuses the live data-plane tunables (manual tier /
    /// adaptive FEC), so a hop or a return home never reverts the operator's
    /// pinned link rate back to the boot-time config.
    async fn respawn_group(&self) -> bool {
        self.backend.restart_planes().await.is_ok()
    }

    async fn pick_hop_target(&self, current: u8, enabled: Option<&BTreeSet<u8>>) -> u8 {
        let scan = self.backend.scan_channels();
        crate::channel::pick_hop_target(scan, current, &self.cfg.band, enabled).await
    }

    async fn restore_monitor_if_needed(&self, current: u8) {
        self.backend.restore_after_scan(current).await
    }

    fn bind_active(&self) -> bool {
        bind_active()
    }

    fn paired(&self) -> bool {
        wfb_tx_key().exists()
    }

    fn write_sidecar(&self, name: &str, value: &serde_json::Value) {
        let _ = write_sidecar(&run_path(name), value);
    }
}
