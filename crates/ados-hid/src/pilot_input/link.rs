//! The controller loop's side of the ground station's pilot relay socket: one
//! connection per selected drone, that drone's state folded into a shared view,
//! and the frames the loop queues.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use ados_link_model::control_mode::{ControlMode, ModeSource};
use ados_link_model::pilot_target::{PilotTarget, TargetFollower};
use ados_link_model::selection::SELECTION_FILE;
use ados_protocol::local_socket::UnixStream;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use super::feedback::PilotView;
use super::status::ModeTracker;
use super::wire;

/// The pause between attempts to connect to the relay.
const RETRY: Duration = Duration::from_secs(1);
/// How often the selected drone is read.
const TARGET_INTERVAL: Duration = Duration::from_millis(500);

/// What the relay link shares with the pad loop.
#[derive(Default)]
pub struct Shared {
    /// The device id of the drone `view` and `modes` are about.
    of: Option<String>,
    pub view: PilotView,
    pub modes: ModeTracker,
}

impl Shared {
    /// What is known about `target`. Until the link follows a new selection
    /// that is nothing: the last state is the earlier drone's.
    pub fn seen(&self, target: Option<&str>) -> (PilotView, (ControlMode, ModeSource)) {
        if self.of.as_deref() == target {
            return (self.view.clone(), self.modes.effective());
        }
        let view = PilotView {
            state: None,
            relay_up: self.view.relay_up,
        };
        (view, self.modes.without_drone().effective())
    }
}

/// Follow the selected drone for the life of the process.
pub async fn follow_target(run_dir: PathBuf, tx: watch::Sender<PilotTarget>) {
    let mut follower = TargetFollower::default();
    let mut tick = tokio::time::interval(TARGET_INTERVAL);
    loop {
        tick.tick().await;
        let target = follower.read(&run_dir, Path::new(SELECTION_FILE), SystemTime::now());
        tx.send_if_modified(|cur| {
            let changed = *cur != target;
            if changed {
                tracing::info!(
                    device_id = target.as_deref().ok(),
                    block = target.as_ref().err().map(|b| b.as_str()),
                    "native controller drone"
                );
                *cur = target;
            }
            changed
        });
    }
}

/// The relay link: connect, subscribe to the target, fold its `state` messages
/// into the shared view, and write whatever the pad loop queues. Another target
/// is another connection, so a state still queued for the earlier drone is
/// never read as the new one's. Reconnects every second.
pub async fn relay_link(
    sock: PathBuf,
    shared: Arc<Mutex<Shared>>,
    epoch: Instant,
    mut rx: mpsc::Receiver<Value>,
    mut target: watch::Receiver<Option<String>>,
) {
    loop {
        let stream = match UnixStream::connect(&sock).await {
            Ok(s) => s,
            Err(_) => {
                shared.lock().unwrap().view.relay_up = false;
                // Drain while down: a stick frame is worthless once late.
                let deadline = tokio::time::sleep(RETRY);
                tokio::pin!(deadline);
                loop {
                    tokio::select! {
                        _ = &mut deadline => break,
                        m = rx.recv() => if m.is_none() { return },
                    }
                }
                continue;
            }
        };
        let (mut r, mut w) = stream.into_split();
        let of = target.borrow_and_update().clone();
        if let Some(t) = of.as_deref() {
            if wire::write_msg(&mut w, &wire::subscribe(t)).await.is_err() {
                continue;
            }
        }
        tracing::info!(target_device = of.as_deref(), "pilot relay connected");
        {
            let mut s = shared.lock().unwrap();
            if s.of != of {
                s.of = of.clone();
                s.view.state = None;
                s.modes = s.modes.without_drone();
            }
            s.view.relay_up = true;
        }
        // Frame reads are not cancel-safe, so they run in a task of their own
        // and never race the writes below.
        let (reader_shared, reader_of) = (shared.clone(), of.clone());
        let mut reader = tokio::spawn(async move {
            loop {
                match wire::read_msg(&mut r).await {
                    Ok(Some(m)) if m["op"] == "state" => {
                        let now = epoch.elapsed().as_millis() as u64;
                        let mut s = reader_shared.lock().unwrap();
                        if s.of != reader_of {
                            return;
                        }
                        if let Some(mode) = m["control_mode"].as_str().and_then(ControlMode::parse)
                        {
                            s.modes.report(mode);
                        }
                        s.view.state = Some((m, now));
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => return,
                    Err(e) => {
                        tracing::warn!(error = %e, "pilot relay read failed");
                        return;
                    }
                }
            }
        });
        let retarget = loop {
            tokio::select! {
                // The queue first: a release for the earlier drone goes out
                // before the link moves on.
                biased;
                m = rx.recv() => match m {
                    Some(m) => if let Err(e) = wire::write_msg(&mut w, &m).await {
                        tracing::warn!(error = %e, "pilot relay write failed");
                        break false;
                    },
                    None => {
                        reader.abort();
                        return;
                    }
                },
                changed = target.changed() => if changed.is_ok() && *target.borrow() != of {
                    break true;
                } else if changed.is_err() {
                    reader.abort();
                    return;
                },
                _ = &mut reader => break false,
            }
        };
        reader.abort();
        if !retarget {
            tracing::warn!("pilot relay disconnected");
            shared.lock().unwrap().view.relay_up = false;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    const LIMIT: Duration = Duration::from_secs(5);

    fn id(n: u8) -> Option<String> {
        Some(format!("drone-000{n}"))
    }

    async fn next(s: &mut UnixStream) -> Value {
        tokio::time::timeout(LIMIT, wire::read_msg(s))
            .await
            .expect("no frame")
            .unwrap()
            .expect("closed")
    }

    async fn state(s: &mut UnixStream, mode: &str) {
        let body =
            ados_protocol::pilot::encode_op("state", &serde_json::json!({ "control_mode": mode }));
        ados_protocol::pilot::write_msg(s, &body.unwrap())
            .await
            .unwrap();
    }

    async fn until(what: &str, mut f: impl FnMut() -> bool) {
        let by = Instant::now() + LIMIT;
        while !f() {
            assert!(Instant::now() < by, "{what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn another_drone_is_another_connection_with_nothing_of_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pilot.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (tx, rx) = mpsc::channel(8);
        let (target_tx, target) = watch::channel(id(1));
        tokio::spawn(relay_link(sock, shared.clone(), Instant::now(), rx, target));

        let (mut one, _) = listener.accept().await.unwrap();
        assert_eq!(next(&mut one).await["target_device"], "drone-0001");
        state(&mut one, "fc_manual").await;
        until("the first drone's state", || {
            shared
                .lock()
                .unwrap()
                .seen(id(1).as_deref())
                .0
                .state
                .is_some()
        })
        .await;
        let (view, (mode, _)) = shared.lock().unwrap().seen(id(1).as_deref());
        assert!(view.relay_up);
        assert_eq!(mode, ControlMode::FcManual);
        // The pad loop already follows drone 2: drone 1's state is not its.
        let (view, (mode, src)) = shared.lock().unwrap().seen(id(2).as_deref());
        assert!(view.state.is_none());
        assert_eq!((mode, src), (ControlMode::Ados, ModeSource::Default));

        // The release for drone 1 goes out on its own connection.
        tx.send(wire::release(7, "drone-0001")).await.unwrap();
        target_tx.send(id(2)).unwrap();
        let release = next(&mut one).await;
        assert_eq!(
            (&release["op"], &release["target_device"]),
            (&"release".into(), &"drone-0001".into())
        );
        let (mut two, _) = listener.accept().await.unwrap();
        let sub = next(&mut two).await;
        assert_eq!(
            (&sub["op"], &sub["target_device"]),
            (&"subscribe".into(), &"drone-0002".into())
        );
        assert!(shared
            .lock()
            .unwrap()
            .seen(id(2).as_deref())
            .0
            .state
            .is_none());

        // Nothing selected: connected, subscribed to nobody.
        target_tx.send(None).unwrap();
        let (mut none, _) = listener.accept().await.unwrap();
        let quiet = tokio::time::timeout(Duration::from_millis(100), wire::read_msg(&mut none));
        assert!(quiet.await.is_err());
        assert!(shared.lock().unwrap().seen(None).0.relay_up);
    }
}
