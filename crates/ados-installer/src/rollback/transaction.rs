//! The upgrade transaction: what one run is changing on an installed node, on
//! disk before each change is made.
//!
//! The journal ([`JOURNAL`] under [`ROLLBACK_DIR`]) names every binary the run
//! replaced or added and the copies it took of the agent wheel, the node's
//! config files and the systemd units. Each entry is written, and flushed to
//! the card, before the change it covers. Whatever kills the installer, the
//! next run therefore reads what was touched and puts the previous build back
//! before it does anything else. A journal that exists is a transaction that
//! never finished: the run that passes its health gate deletes it, and so does
//! a rollback that restored everything.
//!
//! A rollback that could not restore everything keeps the journal with what is
//! left. The next [`Transaction::open`] continues it, so its copies stay those
//! of the last whole build.
//!
//! Only a node that already runs the agent has a build to go back to. On a
//! first install the transaction stays closed and every `record_*` does nothing.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::units;
use crate::steps::fetch_binaries::link_over;
use crate::{env, fault};

/// Where the retained agent wheels and the transaction live.
pub const ROLLBACK_DIR: &str = "/opt/ados/rollback";

/// The journal's file name.
pub const JOURNAL: &str = "transaction.json";

/// How far a transaction got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Files are changing under the running services.
    Placing,
    /// The services are being moved onto the files on disk.
    Restarting,
}

/// A config file as it was when the transaction opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedFile {
    /// Where the file belongs.
    pub path: PathBuf,
    /// The saved copy, or `None` when the file did not exist.
    pub copy: Option<PathBuf>,
}

/// The journal's contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    /// How far the run got.
    pub state: State,
    /// The agent version being replaced.
    pub from_version: Option<String>,
    /// Binaries whose outgoing copy is retained at `<dest>.prev`.
    pub replaced: BTreeSet<PathBuf>,
    /// Binaries that did not exist before.
    pub created: BTreeSet<PathBuf>,
    /// The saved wheel of the agent package being replaced.
    pub wheel: Option<PathBuf>,
    /// The saved config files.
    pub files: Vec<SavedFile>,
    /// The saved systemd units ([`units::snapshot_units`]).
    pub units: Option<PathBuf>,
}

impl Journal {
    fn new(from_version: Option<String>) -> Self {
        Journal {
            state: State::Placing,
            from_version,
            replaced: BTreeSet::new(),
            created: BTreeSet::new(),
            wheel: None,
            files: Vec::new(),
            units: None,
        }
    }
}

/// The transaction of one installer run.
#[derive(Debug)]
pub struct Transaction {
    dir: PathBuf,
    journal: Option<Journal>,
    /// Held for the life of the run, so a second installer cannot take this
    /// one's open journal for an interrupted upgrade.
    lock: Option<File>,
}

impl Transaction {
    /// The transaction kept under `dir`, closed until loaded or opened.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Transaction {
            dir: dir.into(),
            journal: None,
            lock: None,
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.join(JOURNAL)
    }

    /// Whether this run has changes a rollback would undo.
    pub fn is_open(&self) -> bool {
        self.journal.is_some()
    }

    /// The journal of an open transaction.
    pub fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }

    /// Take the installer lock. `false` when another installer holds it.
    pub fn lock(&mut self) -> io::Result<bool> {
        std::fs::create_dir_all(&self.dir)?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("lock"))?;
        match file.try_lock() {
            Ok(()) => {
                self.lock = Some(file);
                Ok(true)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Read an unfinished transaction from disk. Returns whether there is one.
    /// A journal that does not parse is moved aside, so it is reported once and
    /// never blocks the installs after it.
    pub fn load(&mut self) -> io::Result<bool> {
        let path = self.path();
        let body = match std::fs::read(&path) {
            Ok(body) => body,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        match serde_json::from_slice(&body) {
            Ok(journal) => {
                self.journal = Some(journal);
                Ok(true)
            }
            Err(e) => {
                std::fs::rename(&path, path.with_extension("unreadable"))?;
                Err(io::Error::new(io::ErrorKind::InvalidData, e))
            }
        }
    }

    /// Open the transaction, saving `files` as they are now. One that is still
    /// open is continued: what it already saved is kept.
    pub fn open(&mut self, from_version: Option<String>, files: &[&Path]) -> io::Result<()> {
        let mut journal = self
            .journal
            .clone()
            .unwrap_or_else(|| Journal::new(from_version));
        let saved = self.dir.join("files");
        std::fs::create_dir_all(&saved)?;
        owner_only(&saved)?;
        for path in files {
            if journal.files.iter().any(|f| f.path == *path) {
                continue;
            }
            let copy = match (path.is_file(), path.file_name()) {
                (true, Some(name)) => Some(copy_durable(path, &saved.join(name))?),
                _ => None,
            };
            journal.files.push(SavedFile {
                path: path.to_path_buf(),
                copy,
            });
        }
        env::sync_dir(&saved)?;
        self.journal = Some(journal);
        self.save()
    }

    /// Whether `dest` was already replaced or added in this transaction.
    pub fn holds(&self, dest: &Path) -> bool {
        self.journal
            .as_ref()
            .is_some_and(|j| j.replaced.contains(dest) || j.created.contains(dest))
    }

    /// Record that the binary at `dest` is about to be replaced (its outgoing
    /// copy is already at `<dest>.prev`) or, when `existed` is false, added.
    pub fn record_placement(&mut self, dest: &Path, existed: bool) -> io::Result<()> {
        if self.holds(dest) {
            return Ok(());
        }
        let Some(journal) = &mut self.journal else {
            return Ok(());
        };
        if existed {
            journal.replaced.insert(dest.to_path_buf());
        } else {
            journal.created.insert(dest.to_path_buf());
        }
        self.save()
    }

    /// Save `wheel`, the retained wheel of the installed agent package, before
    /// the package is replaced. It is copied, because the retained file is
    /// overwritten when the new build carries the same version.
    pub fn record_wheel(&mut self, wheel: &Path) -> io::Result<()> {
        if self.journal.as_ref().is_none_or(|j| j.wheel.is_some()) {
            return Ok(());
        }
        let Some(name) = wheel.file_name() else {
            return Ok(());
        };
        let saved = self.dir.join("wheel");
        let _ = std::fs::remove_dir_all(&saved);
        std::fs::create_dir_all(&saved)?;
        let copy = copy_durable(wheel, &saved.join(name))?;
        env::sync_dir(&saved)?;
        if let Some(journal) = &mut self.journal {
            journal.wheel = Some(copy);
        }
        self.save()
    }

    /// Put a saved wheel that was just reinstalled back among the retained ones,
    /// over the new build's when both carry the same version.
    pub(super) fn retain_wheel(&self, saved: &Path) -> io::Result<()> {
        match saved.file_name() {
            Some(name) => link_over(saved, &self.dir.join(name)),
            None => Ok(()),
        }
    }

    /// Save every unit in `systemd_dir` that deploying `shipped` (the new
    /// release's unit dir) may change.
    pub fn record_units(&mut self, shipped: &Path, systemd_dir: &Path) -> io::Result<()> {
        if self.journal.as_ref().is_none_or(|j| j.units.is_some()) {
            return Ok(());
        }
        let saved = self.dir.join("units");
        units::snapshot_units(systemd_dir, &units::scope(shipped), &saved)?;
        if let Some(journal) = &mut self.journal {
            journal.units = Some(saved);
        }
        self.save()
    }

    /// Record that the services are about to be stopped and started, so a
    /// rollback from here on cycles all of them rather than the ones whose
    /// files changed.
    pub fn restarting(&mut self) -> io::Result<()> {
        let Some(journal) = &mut self.journal else {
            return Ok(());
        };
        journal.state = State::Restarting;
        self.save()
    }

    /// End the transaction: flush what the run changed with `flush`, then
    /// delete the journal. In that order, so a power cut never leaves a node
    /// without a journal and without part of the build it stood for.
    pub fn close(&mut self, flush: &mut dyn FnMut()) -> io::Result<()> {
        if self.journal.is_none() {
            return Ok(());
        }
        flush();
        fault::point();
        match std::fs::remove_file(self.path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        env::sync_dir(&self.dir)?;
        self.journal = None;
        fault::point();
        Ok(())
    }

    /// Keep the transaction open with only what is `left` to restore.
    pub(super) fn keep(&mut self, left: Journal) -> io::Result<()> {
        self.journal = Some(left);
        self.save()
    }

    fn save(&self) -> io::Result<()> {
        let Some(journal) = &self.journal else {
            return Ok(());
        };
        let body = serde_json::to_vec_pretty(journal)?;
        fault::point();
        ados_protocol::sidecar::write_atomic(&self.path(), &body, 0o600)?;
        fault::point();
        Ok(())
    }
}

/// Flush every pending write on the node to its card.
pub fn flush_node() {
    let _ = ados_term::exec::run("sync", &[]);
}

/// Copy `from` to `to` with its permission bits, flushed to the disk.
pub(super) fn copy_durable(from: &Path, to: &Path) -> io::Result<PathBuf> {
    std::fs::copy(from, to)?;
    env::flush(&File::open(to)?)?;
    fault::point();
    Ok(to.to_path_buf())
}

/// Close `dir` to everyone but root: the saved config carries secrets.
#[cfg(unix)]
fn owner_only(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn owner_only(_dir: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_journal_reads_back_what_the_run_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, "agent: {}\n").unwrap();
        let absent = dir.path().join("host.conf");
        let wheel = dir.path().join("ados_drone_agent-1.0.0-py3-none-any.whl");
        std::fs::write(&wheel, "old wheel").unwrap();
        let root = dir.path().join("rollback");

        let mut tx = Transaction::at(&root);
        tx.open(Some("1.0.0".into()), &[&config, &absent]).unwrap();
        tx.record_wheel(&wheel).unwrap();
        let (a, b) = (Path::new("/opt/ados/bin/a"), Path::new("/opt/ados/bin/b"));
        tx.record_placement(a, true).unwrap();
        tx.record_placement(b, false).unwrap();
        // A second placement of an added binary does not make it a replaced one.
        tx.record_placement(b, true).unwrap();
        tx.restarting().unwrap();

        // The same version is built again over the retained wheel, and the
        // config is migrated: the saved copies are the run's own.
        std::fs::write(&wheel, "new wheel").unwrap();
        std::fs::write(&config, "agent: {new: 1}\n").unwrap();

        let mut next = Transaction::at(&root);
        assert!(next.load().unwrap());
        assert_eq!(next.journal(), tx.journal());
        let journal = next.journal().unwrap();
        assert_eq!(journal.state, State::Restarting);
        assert_eq!(journal.from_version.as_deref(), Some("1.0.0"));
        assert_eq!(journal.replaced, BTreeSet::from([a.to_path_buf()]));
        assert_eq!(journal.created, BTreeSet::from([b.to_path_buf()]));
        let saved = |p: &Option<PathBuf>| std::fs::read_to_string(p.as_ref().unwrap()).unwrap();
        assert_eq!(saved(&journal.wheel), "old wheel");
        assert_eq!(saved(&journal.files[0].copy), "agent: {}\n");
        assert_eq!(journal.files[1].copy, None);

        // Continuing it keeps the first copies.
        next.open(Some("2.0.0".into()), &[&config, &absent])
            .unwrap();
        assert_eq!(next.journal(), tx.journal());

        next.close(&mut || {}).unwrap();
        assert!(!next.is_open());
        assert!(!Transaction::at(&root).load().unwrap());
    }

    #[test]
    fn a_first_install_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut tx = Transaction::at(dir.path());
        tx.record_placement(Path::new("/opt/ados/bin/a"), true)
            .unwrap();
        tx.record_units(dir.path(), dir.path()).unwrap();
        tx.restarting().unwrap();
        assert!(!tx.is_open());
        assert!(!tx.load().unwrap());
    }

    #[test]
    fn an_unreadable_journal_is_reported_once_and_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(JOURNAL), "{\"state\":").unwrap();
        let mut tx = Transaction::at(dir.path());
        assert!(tx.load().is_err());
        assert!(!tx.load().unwrap());
    }

    #[test]
    fn a_second_installer_is_turned_away_while_the_first_runs() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Transaction::at(dir.path());
        assert!(first.lock().unwrap());
        let mut second = Transaction::at(dir.path());
        assert!(!second.lock().unwrap());
        drop(first);
        assert!(second.lock().unwrap());
    }
}
