//! The operator actions received lately, by id. A surface behind a lossy link
//! repeats an action under one id until the published state echoes it; each id
//! acts once.

use std::collections::VecDeque;

use ados_protocol::pilot::{ActionEcho, ActionReq, ActionResult};

use super::{Out, Pilot, Reply};

/// An action is remembered this long: past the last repeat of a surface that
/// gives up after 2 s, with room for a slow radio.
pub const ACTION_MEMORY_MS: u64 = 5000;
/// Actions remembered at once, the oldest dropped first.
const ACTIONS_KEPT: usize = 8;
/// Actions the state echoes: it shares one radio frame with the rest.
const ACTIONS_ECHOED: usize = 4;

/// One press on one surface instance. The name is part of it: a surface that
/// counts its ids from 1 again after a restart asks for something new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActionKey {
    src: String,
    sid: Option<String>,
    name: String,
    id: String,
}

impl ActionKey {
    /// `None` for an action sent without an id.
    pub(super) fn of(a: &ActionReq, sid: Option<&str>) -> Option<Self> {
        Some(Self {
            src: a.src.clone(),
            sid: sid.map(str::to_owned),
            name: a.name.clone(),
            id: a.id.clone()?,
        })
    }
}

#[derive(Debug, Clone)]
struct Entry {
    key: ActionKey,
    at_ms: u64,
    /// The reply's token while the action waits on the FC.
    token: Option<u64>,
    result: Option<ActionResult>,
}

#[derive(Debug, Default)]
pub(super) struct ActionLog(VecDeque<Entry>);

impl ActionLog {
    /// The reply to an action already received: its result, or nothing while
    /// it waits on the FC (the first request carries the answer). `None` for
    /// a new action.
    pub(super) fn repeated(&self, a: &ActionReq, sid: Option<&str>, now_ms: u64) -> Option<Reply> {
        let id = a.id.as_deref()?;
        self.fresh(now_ms)
            .find(|e| {
                e.key.id == id
                    && e.key.name == a.name
                    && e.key.src == a.src
                    && e.key.sid.as_deref() == sid
            })
            .map(|e| e.result.clone().map_or(Reply::None, Reply::Action))
    }

    pub(super) fn record(&mut self, key: ActionKey, reply: &Reply, now_ms: u64) {
        let (token, result) = match reply {
            Reply::Deferred(t) => (Some(*t), None),
            Reply::Action(r) => (None, Some(r.clone())),
            _ => (None, None),
        };
        if self.0.len() == ACTIONS_KEPT {
            self.0.pop_front();
        }
        self.0.push_back(Entry {
            key,
            at_ms: now_ms,
            token,
            result,
        });
    }

    fn settle(&mut self, token: u64, result: &ActionResult) {
        if let Some(e) = self.0.iter_mut().find(|e| e.token == Some(token)) {
            e.token = None;
            e.result = Some(result.clone());
        }
    }

    /// What the published state says of them, newest first.
    pub(super) fn echo(&self, now_ms: u64) -> Vec<ActionEcho> {
        self.fresh(now_ms)
            .take(ACTIONS_ECHOED)
            .map(|e| ActionEcho {
                id: e.key.id.clone(),
                ok: e.result.as_ref().map(|r| r.ok),
                err: e.result.as_ref().and_then(|r| r.err.clone()),
            })
            .collect()
    }

    /// Newest first.
    fn fresh(&self, now_ms: u64) -> impl Iterator<Item = &Entry> {
        self.0
            .iter()
            .rev()
            .take_while(move |e| now_ms.saturating_sub(e.at_ms) < ACTION_MEMORY_MS)
    }
}

impl Pilot {
    /// The reply to an action: its result, or a token when the FC has yet to
    /// answer it.
    pub(super) fn reply_or_defer(&mut self, result: ActionResult) -> Reply {
        let token = self.reply_token + 1;
        match self
            .take
            .defer(token, result)
            .or_else(|r| self.arming.defer(token, r))
        {
            Ok(()) => {
                self.reply_token = token;
                Reply::Deferred(token)
            }
            Err(r) => Reply::Action(r),
        }
    }

    /// Answer a deferred action.
    pub(super) fn answer(&mut self, token: u64, result: ActionResult) {
        self.recent.settle(token, &result);
        self.out.push(Out::Answer(token, result));
    }
}
