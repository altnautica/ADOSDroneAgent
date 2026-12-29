//! The `pilot.v1` socket server.
//!
//! An operator's frame may name the drone it is for, by its device id
//! (`target_device`). This pilot flies one aircraft: a frame that names another
//! is refused. An action gets `target_mismatch`; any other frame is dropped,
//! and a subscriber that named another drone gets nothing. The refusal is here
//! as well as at the ground station because a frame that reached the wrong
//! aircraft is the last place it can still be stopped.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

#[cfg(unix)]
use ados_protocol::pilot;
use ados_protocol::pilot::Request;
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(unix)]
use tokio::sync::watch;
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::core::Reply;

/// A request for the core task, the surface instance id its frame carried
/// (`sid`, [`pilot::surface_sid`]), and the slot for its reply.
pub type CoreReq = (Request, Option<String>, oneshot::Sender<Reply>);

/// The setup engine's entry point for `setup.*` ops. `sink` reaches the
/// requesting client, for the 5 Hz step stream of `setup.subscribe`.
pub trait SetupHandler: Send + Sync + 'static {
    fn handle(
        &self,
        op: String,
        body: rmpv::Value,
        sink: mpsc::Sender<Vec<u8>>,
    ) -> Pin<Box<dyn Future<Output = rmpv::Value> + Send>>;
}

/// Shared by every client connection.
#[derive(Clone)]
pub struct Shared {
    pub core: mpsc::Sender<CoreReq>,
    /// Encoded server messages for subscribers (state, obstacles, sticks,
    /// lease.revoked).
    pub publish: broadcast::Sender<Arc<Vec<u8>>>,
    /// This drone's device id, which a frame's `target_device` must name.
    pub device_id: Arc<str>,
    pub setup: Option<Arc<dyn SetupHandler>>,
}

/// Bind `path` (replacing a stale socket) and serve until the task is dropped.
#[cfg(unix)]
pub async fn serve(path: &Path, shared: Shared) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    set_mode(path);
    tracing::info!(path = %path.display(), "pilot_socket_listening");
    loop {
        let (stream, _) = listener.accept().await?;
        let shared = shared.clone();
        tokio::spawn(async move {
            if let Err(e) = client(stream, shared).await {
                tracing::debug!(error = %e, "pilot_client_closed");
            }
        });
    }
}

/// Non-unix hosts have no `pilot.v1` socket.
#[cfg(not(unix))]
pub async fn serve(_path: &Path, _shared: Shared) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "unix sockets are unavailable on this platform",
    ))
}

#[cfg(unix)]
fn set_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660)) {
        tracing::warn!(error = %e, "pilot_socket_chmod_failed");
    }
}

#[cfg(unix)]
impl Shared {
    /// Whether a frame for `target` is for this pilot's aircraft.
    fn is_ours(&self, target: Option<&str>) -> bool {
        target.is_none_or(|t| t == &*self.device_id)
    }
}

#[cfg(unix)]
async fn client(stream: UnixStream, shared: Shared) -> Result<(), pilot::PilotWireError> {
    let (mut rd, mut wr) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(256);
    let writer = tokio::spawn(async move {
        while let Some(body) = out_rx.recv().await {
            if pilot::write_msg(&mut wr, &body).await.is_err() {
                break;
            }
        }
    });
    let mut subscription: Option<watch::Sender<Option<String>>> = None;
    let result = loop {
        let body = match pilot::read_msg(&mut rd).await {
            Ok(Some(b)) => b,
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        };
        let pilot::ClientFrame {
            request: req,
            sid,
            target_device: target,
        } = match pilot::decode_client(&body) {
            Ok(f) => f,
            Err(e) => {
                tracing::debug!(error = %e, "pilot_request_rejected");
                continue;
            }
        };
        if !shared.is_ours(target.as_deref()) && !matches!(req, Request::Subscribe) {
            tracing::debug!(target_device = ?target, "pilot_frame_for_another_drone");
            if let Request::Action(a) = req {
                let refusal = pilot::ActionResult {
                    name: a.name,
                    id: a.id,
                    ok: false,
                    err: Some(pilot::TARGET_MISMATCH.to_owned()),
                };
                if let Ok(b) = pilot::encode_op("action_result", &refusal) {
                    let _ = out_tx.send(b).await;
                }
            }
            continue;
        }
        match req {
            Request::Subscribe => match &subscription {
                Some(s) => {
                    s.send_replace(target);
                }
                None => {
                    let (tx, rx) = watch::channel(target);
                    subscription = Some(tx);
                    spawn_forwarder(shared.clone(), rx, out_tx.clone());
                }
            },
            Request::Other { op, body } if op.starts_with("setup.") => {
                let reply = match &shared.setup {
                    Some(h) => h.handle(op.clone(), body, out_tx.clone()).await,
                    None => error_map("setup_unavailable"),
                };
                if let Ok(bytes) = pilot::encode_op(&op, &reply) {
                    let _ = out_tx.send(bytes).await;
                }
            }
            Request::Other { op, .. } => {
                tracing::debug!(op, "pilot_unknown_op");
            }
            req => {
                let op = op_name(&req);
                let action = matches!(req, Request::Action(_));
                let (tx, rx) = oneshot::channel();
                if shared.core.send((req, sid, tx)).await.is_err() {
                    break Ok(());
                }
                let out = out_tx.clone();
                let answer = async move {
                    let encoded = match rx.await {
                        Ok(Reply::Lease(l)) => pilot::encode_op(op, &l).ok(),
                        Ok(Reply::Action(a)) => pilot::encode_op("action_result", &a).ok(),
                        _ => None,
                    };
                    if let Some(b) = encoded {
                        let _ = out.send(b).await;
                    }
                };
                // An action may wait on the FC (Take control): its answer
                // never holds up the sticks and heartbeats behind it.
                if action {
                    tokio::spawn(answer);
                } else {
                    answer.await;
                }
            }
        }
    };
    drop(out_tx);
    let _ = writer.await;
    result
}

#[cfg(unix)]
fn op_name(req: &Request) -> &'static str {
    match req {
        Request::LeaseAcquire { .. } => "lease.acquire",
        _ => "reply",
    }
}

#[cfg(unix)]
fn error_map(err: &str) -> rmpv::Value {
    rmpv::Value::Map(vec![
        (rmpv::Value::from("ok"), rmpv::Value::from(false)),
        (rmpv::Value::from("err"), rmpv::Value::from(err)),
    ])
}

#[cfg(unix)]
fn spawn_forwarder(
    shared: Shared,
    target: watch::Receiver<Option<String>>,
    out: mpsc::Sender<Vec<u8>>,
) {
    let mut rx = shared.publish.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    if !shared.is_ours(target.borrow().as_deref()) {
                        continue;
                    }
                    // A slow subscriber drops messages rather than stalling the core.
                    if out.try_send(msg.as_ref().clone()).is_err() && out.is_closed() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    tracing::debug!(skipped = n, "pilot_subscriber_lagged");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

#[cfg(all(test, unix))]
mod tests;
