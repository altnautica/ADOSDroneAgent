//! One surface's connection to the relay: its frames in the order it sent them,
//! the states it subscribed to and the answers to its actions.

use std::sync::Arc;
use std::time::Duration;

use ados_protocol::pilot::{self, ActionReq, ActionResult, ClientFrame, Request};
use bytes::Bytes;
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::leg::Kind;
use super::roster::{Heard, Refusal, Unnamed};
use super::PilotRelay;

/// Messages queued per client before a state is dropped for it.
const CLIENT_QUEUE: usize = 64;
/// How often a subscriber says it still wants its drone.
const WANT_INTERVAL: Duration = Duration::from_secs(1);
/// How long an action waits for the drone's answer. Longer than any surface
/// waits, so a surface times out on the drone rather than on this relay.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// One action as a client sent it.
pub(super) struct Action {
    pub(super) req: ActionReq,
    pub(super) sid: Option<String>,
    /// The drone's device id.
    pub(super) target: String,
    pub(super) body: Vec<u8>,
    pub(super) at: Instant,
}

/// The relay's own answer to an action it did not send.
fn refused(req: ActionReq, why: Refusal) -> ActionResult {
    ActionResult {
        name: req.name,
        id: req.id,
        ok: false,
        err: Some(why.as_str().to_owned()),
    }
}

/// Hand one subscriber the states of the drone it wants, without waiting: a
/// state its queue cannot take now is dropped and counted (`drop_frame`).
pub(super) async fn forward_states(
    relay: Arc<PilotRelay>,
    mut rx: broadcast::Receiver<Heard>,
    mut target: watch::Receiver<Option<String>>,
    unnamed: Arc<Unnamed>,
    out: mpsc::Sender<Bytes>,
) {
    let wanted = |target: &watch::Receiver<Option<String>>| {
        let named = target.borrow().clone();
        unnamed.or_named(&relay.roster, named)
    };
    let mut want = tokio::time::interval(WANT_INTERVAL);
    loop {
        let heard = tokio::select! {
            heard = rx.recv() => heard,
            _ = want.tick() => {
                if let Ok(id) = wanted(&target) {
                    relay.roster.want(&id);
                }
                continue;
            }
            changed = target.changed() => {
                if changed.is_err() {
                    break;
                }
                want.reset_immediately();
                continue;
            }
        };
        match heard {
            Ok(heard) => {
                if !wanted(&target).is_ok_and(|id| relay.roster.shows(&id, &heard)) {
                    continue;
                }
                match out.try_send(heard.body) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        relay.counters.note_pilot_state_subscriber_dropped(1);
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                relay.counters.note_pilot_state_subscriber_dropped(n);
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// Send one client's actions in the order it gave them, and answer each. An
/// action that waits for the hotspot leg to open holds back only the actions
/// after it, never the sticks.
async fn run_actions(
    relay: Arc<PilotRelay>,
    mut actions: mpsc::Receiver<Action>,
    out: mpsc::Sender<Bytes>,
) {
    let mut waiting = JoinSet::new();
    while let Some(action) = actions.recv().await {
        while waiting.try_join_next().is_some() {}
        match relay.act(&action).await {
            Ok(answer) => {
                let out = out.clone();
                waiting.spawn(async move {
                    let result = match tokio::time::timeout(ANSWER_WAIT, answer).await {
                        Ok(Ok(result)) => result,
                        Ok(Err(_)) => refused(action.req, Refusal::Unreachable),
                        // The drone has it and has not said how it went, and the
                        // surface gave up waiting long ago.
                        Err(_) => return,
                    };
                    reply(&out, &result).await;
                });
            }
            Err(why) => reply(&out, &refused(action.req, why)).await,
        }
    }
}

async fn reply(out: &mpsc::Sender<Bytes>, result: &ActionResult) {
    if let Ok(b) = pilot::encode_op("action_result", result) {
        let _ = out.send(Bytes::from(b)).await;
    }
}

pub(super) async fn client(relay: Arc<PilotRelay>, stream: UnixStream) {
    let (mut rd, mut wr) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(CLIENT_QUEUE);
    let writer = tokio::spawn(async move {
        while let Some(b) = out_rx.recv().await {
            if pilot::write_msg(&mut wr, &b).await.is_err() {
                break;
            }
        }
    });
    // The state forwarder and the actions waiting for an answer end with the
    // connection.
    let mut tasks = JoinSet::new();
    let (actions, actions_rx) = mpsc::channel(CLIENT_QUEUE);
    tasks.spawn(run_actions(relay.clone(), actions_rx, out_tx.clone()));
    let mut subscription: Option<watch::Sender<Option<String>>> = None;
    let unnamed = Arc::new(Unnamed::default());
    while let Ok(Some(body)) = pilot::read_msg(&mut rd).await {
        let Ok(ClientFrame {
            request,
            sid,
            target_device: named,
        }) = pilot::decode_client(&body)
        else {
            continue;
        };
        let (op, kind, both) = match request {
            Request::Subscribe => {
                match &subscription {
                    Some(s) => {
                        s.send_replace(named);
                    }
                    None => {
                        let (tx, rx) = watch::channel(named);
                        subscription = Some(tx);
                        tasks.spawn(forward_states(
                            relay.clone(),
                            relay.state.subscribe(),
                            rx,
                            unnamed.clone(),
                            out_tx.clone(),
                        ));
                    }
                }
                continue;
            }
            Request::Action(req) => {
                let target = match unnamed.or_named(&relay.roster, named) {
                    Ok(id) => id,
                    Err(why) => {
                        reply(&out_tx, &refused(req, why)).await;
                        continue;
                    }
                };
                let action = Action {
                    req,
                    sid,
                    target,
                    body,
                    at: Instant::now(),
                };
                if let Err(e) = actions.try_send(action) {
                    let busy = refused(e.into_inner().req, Refusal::Unreachable);
                    reply(&out_tx, &busy).await;
                }
                continue;
            }
            Request::Input(_) => ("input", Kind::Input, false),
            Request::Release { .. } => ("release", Kind::Stop, false),
            Request::Bye { .. } => ("bye", Kind::Stop, true),
            Request::SessionTake { .. } => ("session.take", Kind::Other, false),
            Request::Hb { .. } => ("hb", Kind::Other, true),
            _ => continue,
        };
        let target = unnamed.or_named(&relay.roster, named);
        let sent = match &target {
            Ok(id) => relay.send(kind, both, sid.as_deref(), id, &body).await,
            Err(why) => Err(*why),
        };
        if let Err(why) = sent {
            relay.note_unsent(op, target.ok().as_deref(), why);
        }
    }
    tasks.shutdown().await;
    drop(out_tx);
    let _ = writer.await;
}
