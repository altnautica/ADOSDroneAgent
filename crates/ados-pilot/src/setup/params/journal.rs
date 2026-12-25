//! Temporary parameter writes and the journal that undoes them.
//!
//! A temporary value (the TECS stages' `THR_MAX` 0 above all) must not outlive
//! the step that wrote it, even when the agent dies in flight. The journal
//! holds, per parameter, the value to put back. The engine files it with the
//! aircraft state before the temporary value goes out, and an entry leaves it
//! only once the FC has reported that value again.

use std::collections::BTreeMap;

use super::{close, ParamStore, PendingWrite};

/// A put-back the FC did not confirm is tried again after this long.
const RETRY_MS: u64 = 5000;

#[derive(Debug, Clone)]
struct Entry {
    /// The value to put back.
    value: f32,
    /// The temporary value is flown.
    held: bool,
    /// ... by the vehicle's circumstances, not by a step
    /// ([`ParamStore::stand`]).
    standing: bool,
    /// The temporary value went out, so the FC may have it.
    sent: bool,
    /// The entry is on disk.
    saved: bool,
    /// No new put-back before this time.
    retry_ms: u64,
}

#[derive(Debug, Default, Clone)]
pub(super) struct Journal {
    entries: BTreeMap<String, Entry>,
    dirty: bool,
}

impl Journal {
    pub(super) fn has(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// The lasting value of a journaled parameter.
    pub(super) fn original(&self, name: &str) -> Option<f32> {
        self.entries.get(name).map(|e| e.value)
    }

    /// The write may go out: a temporary value only once its entry is on disk.
    pub(super) fn allows(&self, name: &str, w: &PendingWrite) -> bool {
        w.back || self.entries.get(name).is_none_or(|e| e.saved)
    }

    /// A write of `name` went out.
    pub(super) fn note_sent(&mut self, name: &str) {
        if let Some(e) = self.entries.get_mut(name) {
            e.sent = true;
        }
    }

    /// A write of `name` ran out of tries.
    pub(super) fn note_gave_up(&mut self, name: &str, now_ms: u64) {
        if let Some(e) = self.entries.get_mut(name) {
            e.retry_ms = now_ms + RETRY_MS;
        }
    }

    /// The FC reported `value` for `name`, with `pending` the write on its
    /// way. The entry is settled when that is the value to put back, unless a
    /// put-back is queued but not sent yet: the report is older than it.
    pub(super) fn on_value(&mut self, name: &str, value: f32, pending: Option<&PendingWrite>) {
        let settled = self
            .entries
            .get(name)
            .is_some_and(|e| !e.held && close(e.value, value))
            && pending.is_none_or(|w| w.tries > 0);
        if settled {
            self.entries.remove(name);
            self.dirty = true;
        }
    }
}

impl ParamStore {
    /// Queues a temporary write: the value the parameter has now is journaled
    /// and goes back with [`ParamStore::put_back`], or after an agent restart
    /// with [`ParamStore::load_journal`]. A parameter whose value is not known
    /// could never be put back, so its write fails at once.
    pub fn set_temporary(&mut self, name: &str, value: f32) {
        if let Some(e) = self.journal.entries.get_mut(name) {
            e.held = true;
        } else {
            // A write still pending is the value the parameter is meant to have.
            let pending = self.writes.get(name).map(|w| w.value);
            let Some(original) = pending.or_else(|| self.get(name)) else {
                self.failed.push(name.to_string());
                return;
            };
            self.journal.entries.insert(
                name.to_string(),
                Entry {
                    value: original,
                    held: true,
                    standing: false,
                    sent: false,
                    saved: false,
                    retry_ms: 0,
                },
            );
            self.journal.dirty = true;
        }
        self.queue(name, value, false);
    }

    /// Keeps `value` on the FC for as long as the vehicle's circumstances ask
    /// for it, journaled as a temporary value is but held by no step: it stays
    /// between runs, blocks nothing, and goes back with
    /// [`ParamStore::put_back`]. Called again it changes nothing until the
    /// value differs, or the FC did not take it. A step's own temporary value
    /// of `name` is left alone.
    pub fn stand(&mut self, name: &str, value: f32, now_ms: u64) {
        let pending = self.writes.get(name).map(|w| w.value);
        let Some(now_is) = self.get(name) else {
            return;
        };
        if let Some(e) = self.journal.entries.get_mut(name) {
            let asked = close(pending.unwrap_or(now_is), value);
            if e.held && (!e.standing || asked || now_ms < e.retry_ms) {
                return;
            }
            e.held = true;
            e.standing = true;
        } else {
            let original = pending.unwrap_or(now_is);
            if close(original, value) {
                return;
            }
            self.journal.entries.insert(
                name.to_string(),
                Entry {
                    value: original,
                    held: true,
                    standing: true,
                    sent: false,
                    saved: false,
                    retry_ms: 0,
                },
            );
            self.journal.dirty = true;
        }
        self.writes.insert(
            name.to_string(),
            PendingWrite {
                value,
                sent_ms: 0,
                tries: 0,
                back: false,
                replay: true,
            },
        );
    }

    /// The journaled value of `name` goes back. Without a temporary write
    /// held for it, nothing happens.
    pub fn put_back(&mut self, name: &str) {
        let Some(e) = self.journal.entries.get_mut(name).filter(|e| e.held) else {
            return;
        };
        if e.sent {
            e.held = false;
            let value = e.value;
            self.queue(name, value, true);
        } else {
            self.writes.remove(name);
            self.journal.entries.remove(name);
            self.journal.dirty = true;
        }
    }

    /// Every temporary value a step still holds goes back.
    pub fn put_back_all(&mut self) {
        let held: Vec<String> = self
            .journal
            .entries
            .iter()
            .filter(|(_, e)| e.held && !e.standing)
            .map(|(n, _)| n.clone())
            .collect();
        for n in held {
            self.put_back(&n);
        }
    }

    /// The temporary value the FC confirmed is the lasting one.
    pub fn keep(&mut self, name: &str) {
        self.journal.dirty |= self.journal.entries.remove(name).is_some();
    }

    /// A lasting write of a journaled parameter: `value` is what the journal
    /// puts back from now on. False when `name` is not journaled.
    pub(super) fn settle_at(&mut self, name: &str, value: f32) -> bool {
        let Some(e) = self.journal.entries.get_mut(name) else {
            return false;
        };
        e.value = value;
        e.held = false;
        e.saved = false;
        self.journal.dirty = true;
        self.queue(name, value, true);
        true
    }

    /// A temporary value of `name` is held: not refused, not put back.
    pub fn holds(&self, name: &str) -> bool {
        self.journal.entries.get(name).is_some_and(|e| e.held)
    }

    /// A standing value of `name` is held ([`ParamStore::stand`]).
    pub fn stands(&self, name: &str) -> bool {
        let e = self.journal.entries.get(name);
        e.is_some_and(|e| e.held && e.standing)
    }

    /// Values are on their way back, without a step holding them.
    pub fn putting_back(&self) -> bool {
        self.journal.entries.values().any(|e| !e.held)
    }

    /// The journal as it is filed: parameter to the value to put back.
    pub fn journal(&self) -> BTreeMap<String, f32> {
        self.journal
            .entries
            .iter()
            .map(|(n, e)| (n.clone(), e.value))
            .collect()
    }

    /// The journaled parameters that have to go back before the vehicle is
    /// set up again: every one but the standing values.
    pub fn owed(&self) -> Vec<&str> {
        let owed = |e: &Entry| !(e.held && e.standing);
        self.journal
            .entries
            .iter()
            .filter(|(_, e)| owed(e))
            .map(|(n, _)| n.as_str())
            .collect()
    }

    /// The journal changed since it was last filed.
    pub fn journal_dirty(&self) -> bool {
        self.journal.dirty
    }

    /// A temporary write waits for the journal to reach the disk.
    pub fn journal_awaited(&self) -> bool {
        self.journal.entries.values().any(|e| e.held && !e.saved)
    }

    /// The journal is on disk.
    pub fn journal_saved(&mut self) {
        self.journal.dirty = false;
        for e in self.journal.entries.values_mut() {
            e.saved = true;
        }
    }

    /// The journal could not be filed: the temporary writes waiting for it
    /// fail, never sent (a standing one is only dropped: no step waits).
    pub fn refuse_unsaved(&mut self) {
        let writes = &mut self.writes;
        let failed = &mut self.failed;
        self.journal.entries.retain(|name, e| {
            if e.sent || e.saved || !e.held {
                return true;
            }
            writes.remove(name);
            if !e.standing {
                failed.push(name.clone());
            }
            false
        });
    }

    /// Takes over a filed journal: every value in it goes back, armed or not.
    pub fn load_journal(&mut self, filed: &BTreeMap<String, f32>) {
        for (name, value) in filed {
            self.journal.entries.entry(name.clone()).or_insert(Entry {
                value: *value,
                held: false,
                standing: false,
                sent: true,
                saved: true,
                retry_ms: 0,
            });
        }
    }

    /// Queues the put-backs due again: those of a loaded journal, and those
    /// the FC did not confirm. A parameter this firmware does not have has
    /// nothing to put back.
    pub(super) fn replay_journal(&mut self, now_ms: u64) {
        if self.journal.entries.is_empty() {
            return;
        }
        let complete = self.complete();
        let values = &self.values;
        let writes = &mut self.writes;
        let dirty = &mut self.journal.dirty;
        self.journal.entries.retain(|name, e| {
            if e.held || writes.contains_key(name) || now_ms < e.retry_ms {
                return true;
            }
            if complete && !values.contains_key(name) {
                tracing::warn!(param = %name, "fc_setup_put_back_absent");
                *dirty = true;
                return false;
            }
            tracing::info!(param = %name, value = e.value, "fc_setup_put_back");
            writes.insert(
                name.clone(),
                PendingWrite {
                    value: e.value,
                    sent_ms: 0,
                    tries: 0,
                    back: true,
                    replay: true,
                },
            );
            true
        });
    }
}
