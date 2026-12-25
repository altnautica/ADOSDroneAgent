//! The epoch every radio session carries, kept per link key across restarts.
//!
//! A receiver refuses a session whose epoch is below the highest it accepted,
//! so a recording of an earlier session opens nothing. That holds only while
//! each transmitter run uses a higher epoch than the last and each receiver
//! remembers its floor, so both are kept on disk.
//!
//! One file per key, `<wfb key dir>/epoch/<key fingerprint>.json`, written by
//! the one service that runs that key's planes. It sits beside the keys, so
//! what erases or restores one does the same to the other, and a re-pair
//! installs a new key and with it a new file: both ends start clean. Each
//! write is a synced temporary file and a rename, so a power cut leaves the
//! old state or the new one. An epoch is saved before it goes on the air.
//!
//! [`KeyEpochs::claim`] returns one more than the highest epoch this node has
//! used or heard under the key, or the wall clock in seconds when that is
//! higher. The count alone makes epochs rise on a node without a clock. The
//! clock orders transmitters that share an uplink without seeing each other's
//! files (a ground box and a phone), and re-seeds a lost file. What was heard
//! covers the rest: a ground whose clock is behind claims above the drone,
//! which itself claimed above every uplink it had accepted.
//!
//! A receiver without a floor (the first contact after a pairing, or a lost
//! file) accepts the first authentic session it hears. Demanding more would
//! lock out a genuine peer until the next pairing. The live transmitter
//! carries the highest epoch, so its next announcement, at most a second
//! later while it sends, ends any older session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

/// `wfb_tx` and `wfb_rx` read `-e` as a signed 64-bit number.
const MAX_EPOCH: u64 = i64::MAX as u64;

/// The wfb-ng channel id of one plane.
fn channel_id(link_id: u32, radio_port: u8) -> u32 {
    (link_id << 8) | u32::from(radio_port)
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// The last epoch claimed for this node's own transmitters.
    tx: u64,
    /// The highest epoch accepted per received channel id.
    heard: BTreeMap<u32, u64>,
}

impl State {
    fn highest_heard(&self) -> u64 {
        self.heard.values().copied().max().unwrap_or(0)
    }
}

#[derive(Debug, Default)]
struct Shared {
    /// `None` keeps the state in memory only.
    path: Option<PathBuf>,
    state: State,
}

impl Shared {
    fn open(path: PathBuf) -> Self {
        let state = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!(path = %path.display(), error = %e, "session_epoch_state_unreadable");
                State::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "session_epoch_state_unreadable");
                State::default()
            }
        };
        Self {
            path: Some(path),
            state,
        }
    }

    /// A failed write leaves the link running on the state in memory: a
    /// repeated epoch is still accepted, while refusing to transmit would cost
    /// the command link over a full disk.
    fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Err(e) = ados_protocol::sidecar::write_json_atomic(path, &self.state, 0o600) {
            tracing::warn!(path = %path.display(), error = %e, "session_epoch_not_saved");
        }
    }
}

/// The epochs of one link key. Clones share one state; the default is a fresh
/// state that is never saved.
#[derive(Debug, Clone, Default)]
pub struct KeyEpochs(Arc<Mutex<Shared>>);

impl KeyEpochs {
    /// The epochs of the key file at `key`. Every call for the same key
    /// returns the same state. A missing or truncated key has no saved state;
    /// its planes do not start either.
    pub fn for_key(key: &Path) -> Self {
        static OPEN: LazyLock<Mutex<BTreeMap<PathBuf, KeyEpochs>>> = LazyLock::new(Mutex::default);
        let Some(fingerprint) = ados_protocol::pair_proof::key_fingerprint(key) else {
            return Self::default();
        };
        let path = ados_link_model::keys::wfb_key_dir()
            .join("epoch")
            .join(format!("{fingerprint}.json"));
        OPEN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(path.clone())
            .or_insert_with(|| Self::open(path))
            .clone()
    }

    fn open(path: PathBuf) -> Self {
        Self(Arc::new(Mutex::new(Shared::open(path))))
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The epoch for transmitters about to start, saved before it is returned.
    /// Transmitters started together may share one: receivers judge each
    /// channel on its own.
    pub fn claim(&self) -> u64 {
        let clock = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.claim_at(clock)
    }

    fn claim_at(&self, clock_s: u64) -> u64 {
        let mut s = self.lock();
        let used = s.state.tx.max(s.state.highest_heard());
        s.state.tx = used.saturating_add(1).max(clock_s).min(MAX_EPOCH);
        s.save();
        s.state.tx
    }

    /// Whether a peer runs above this node's last claim. Heard from a drone,
    /// it may mean the drone has accepted a higher uplink epoch than ours and
    /// refuses this ground until it claims again.
    pub fn behind(&self) -> bool {
        let s = self.lock();
        s.state.highest_heard() > s.state.tx
    }

    /// The receive plane on `radio_port` of `link_id`.
    pub fn plane(&self, link_id: u32, radio_port: u8) -> PlaneEpochs {
        PlaneEpochs {
            epochs: self.clone(),
            channel_id: channel_id(link_id, radio_port),
        }
    }
}

/// The epoch floor of one receive plane.
#[derive(Debug, Clone)]
pub struct PlaneEpochs {
    epochs: KeyEpochs,
    channel_id: u32,
}

impl PlaneEpochs {
    /// The highest epoch this plane accepted, 0 when it never has.
    pub fn floor(&self) -> u64 {
        let s = self.epochs.lock();
        s.state.heard.get(&self.channel_id).copied().unwrap_or(0)
    }

    /// Raise the floor to an epoch the receiver accepted. The write runs off
    /// the async threads.
    pub async fn accepted(&self, epoch: u64) {
        if epoch <= self.floor() {
            return;
        }
        let plane = self.clone();
        let _ = tokio::task::spawn_blocking(move || plane.raise(epoch)).await;
    }

    fn raise(&self, epoch: u64) {
        let mut s = self.epochs.lock();
        let floor = s.state.heard.entry(self.channel_id).or_default();
        *floor = epoch.max(*floor);
        s.save();
    }

    /// Raise the floor from one line of the receiver's stats stream; lines
    /// that announce no session are ignored.
    pub async fn on_stats_line(&self, line: &str) {
        if let Some(epoch) = parse_session_line(line) {
            self.accepted(epoch).await;
        }
    }

    /// Read a receiver's stats stream to its end for the epochs alone. For
    /// receivers nothing else reads: an unread pipe fills and blocks them.
    pub async fn follow(self, stdout: tokio::process::ChildStdout) {
        let mut lines = ados_proc::lines::BoundedLines::new(stdout);
        while let Some(line) = lines.next_line().await {
            self.on_stats_line(&line).await;
        }
    }
}

/// The epoch of a receiver's `<ts>\tSESSION\t<epoch>:<fec type>:<k>:<n>` line,
/// printed when it accepts a new session key.
fn parse_session_line(line: &str) -> Option<u64> {
    let mut cols = line.trim_end().split('\t');
    let _ts = cols.next()?;
    if cols.next()? != "SESSION" {
        return None;
    }
    cols.next()?.split(':').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_file(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("epoch").join("0011223344556677.json")
    }

    #[test]
    fn claims_rise_across_restarts_without_a_clock() {
        let dir = tempfile::tempdir().unwrap();
        let mut last = 0;
        for _ in 0..3 {
            let epochs = KeyEpochs::open(state_file(&dir));
            for _ in 0..2 {
                let claimed = epochs.claim_at(0);
                assert!(claimed > last);
                last = claimed;
            }
        }
    }

    #[test]
    fn a_clock_that_steps_back_does_not_lower_the_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let first = KeyEpochs::open(state_file(&dir)).claim_at(1_800_000_000);
        assert_eq!(first, 1_800_000_000);
        assert_eq!(KeyEpochs::open(state_file(&dir)).claim_at(100), first + 1);
    }

    #[tokio::test]
    async fn a_write_cut_short_leaves_the_last_saved_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_file(&dir);
        let epochs = KeyEpochs::open(path.clone());
        epochs.plane(0x0100, 1).accepted(41).await;
        let claimed = epochs.claim_at(0);
        // The temporary file of a write that never reached its rename.
        std::fs::write(path.with_file_name("0011223344556677.json.tmp-1"), b"{\"t").unwrap();
        let after = KeyEpochs::open(path);
        assert_eq!(after.plane(0x0100, 1).floor(), 41);
        assert!(after.claim_at(0) > claimed);
    }

    #[test]
    fn an_unreadable_state_is_reseeded_from_the_clock() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_file(&dir);
        let before = KeyEpochs::open(path.clone()).claim_at(1_800_000_000);
        std::fs::write(&path, b"").unwrap();
        let epochs = KeyEpochs::open(path);
        assert_eq!(epochs.plane(0x0100, 1).floor(), 0, "first contact again");
        assert!(epochs.claim_at(1_800_000_060) > before);
    }

    #[test]
    fn epochs_rise_while_the_state_cannot_be_saved() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the state directory belongs.
        std::fs::write(dir.path().join("epoch"), b"").unwrap();
        let epochs = KeyEpochs::open(state_file(&dir));
        assert!(epochs.claim_at(0) < epochs.claim_at(0));
    }

    #[tokio::test]
    async fn a_receiver_keeps_its_floor_per_channel_and_never_lowers_it() {
        let dir = tempfile::tempdir().unwrap();
        let epochs = KeyEpochs::open(state_file(&dir));
        let control = epochs.plane(0x0100, 1);
        control.on_stats_line("5\tSESSION\t70:1:1:2").await;
        control.on_stats_line("6\tSESSION\t69:1:1:2").await;
        control
            .on_stats_line("7\tPKT\t99:0:0:0:0:0:0:0:0:0:0")
            .await;
        let after = KeyEpochs::open(state_file(&dir));
        assert_eq!(after.plane(0x0100, 1).floor(), 70);
        assert_eq!(after.plane(0x0100, 3).floor(), 0);
    }

    #[tokio::test]
    async fn a_claim_goes_above_every_epoch_heard() {
        let epochs = KeyEpochs::default();
        epochs.claim_at(10);
        assert!(!epochs.behind());
        epochs.plane(0x0101, 0).accepted(500).await;
        assert!(epochs.behind());
        assert_eq!(epochs.claim_at(11), 501);
        assert!(!epochs.behind());
    }

    #[test]
    fn a_new_key_starts_clean_and_the_old_one_keeps_its_epochs() {
        let _env = crate::paths::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var(ados_link_model::keys::WFB_KEY_DIR_ENV, dir.path());
        let key = dir.path().join("rx.key");
        std::fs::write(&key, [1u8; 64]).unwrap();
        KeyEpochs::for_key(&key).plane(0x0100, 1).raise(9);
        std::fs::write(&key, [2u8; 64]).unwrap();
        let repaired = KeyEpochs::for_key(&key).plane(0x0100, 1).floor();
        std::fs::write(&key, [1u8; 64]).unwrap();
        let restored = KeyEpochs::for_key(&key).plane(0x0100, 1).floor();
        std::env::remove_var(ados_link_model::keys::WFB_KEY_DIR_ENV);
        assert_eq!((repaired, restored), (0, 9));
    }

    #[test]
    fn a_claim_stays_inside_what_the_wfb_binaries_parse() {
        let epochs = KeyEpochs::default();
        assert_eq!(epochs.claim_at(u64::MAX), i64::MAX as u64);
        assert_eq!(epochs.claim_at(0), i64::MAX as u64);
    }
}
