//! Following the seam M file from a reader's side: open it (trusted or not),
//! copy each new publication out once, reopen a missing, broken or silent
//! file at a fixed pace, and tell whether the map is still live.
//!
//! Every time is the caller's clock, in milliseconds: the follower never
//! reads a clock of its own, so a simulation drives it on simulated time.

use std::path::PathBuf;

use super::{ReadStatus, VoxSnapshot, VoxmapReader};

/// A map whose `seq` has not advanced for longer than this, ms, is stale.
pub const STALE_MS: u64 = 300;

/// The pace of reopening a missing, broken or silent map file, ms: a
/// Navigation restart that recreated the file is picked up, and a vehicle
/// without a map pays one failed open a second.
pub const REOPEN_MS: u64 = 1_000;

/// Which planes a [`Follower`] copies out of each publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Planes {
    /// Occupancy and the distance plane.
    Both,
    /// Occupancy only; `esdf_dm` stays empty.
    Occupancy,
}

/// Reads publications out of one seam M file into a reused buffer.
pub struct Follower {
    path: PathBuf,
    /// Open the file only when its writer is trusted
    /// ([`VoxmapReader::open_trusted`]); unchecked (tests and simulation
    /// only) otherwise.
    trusted: bool,
    planes: Planes,
    reader: Option<VoxmapReader>,
    buf: VoxSnapshot,
    /// When the file was last opened (or tried), and when its `seq` last
    /// advanced, ms.
    opened_ms: Option<u64>,
    advanced_ms: Option<u64>,
}

impl Follower {
    /// A follower of the map at `path`. `trusted` checks the writer chain on
    /// every open; `false` is for tests and simulation only.
    pub fn new(path: PathBuf, trusted: bool, planes: Planes) -> Self {
        Self {
            path,
            trusted,
            planes,
            reader: None,
            buf: VoxSnapshot::default(),
            opened_ms: None,
            advanced_ms: None,
        }
    }

    /// Poll at `now_ms`: the new publication, when one arrived since the last
    /// poll. A missing, refused or broken file, and one whose `seq` has not
    /// advanced for [`REOPEN_MS`], is reopened at that pace.
    pub fn read(&mut self, now_ms: u64) -> Option<&VoxSnapshot> {
        let due = |t: Option<u64>| t.is_none_or(|t| now_ms.saturating_sub(t) >= REOPEN_MS);
        if due(self.advanced_ms.or(self.opened_ms)) && due(self.opened_ms) {
            self.opened_ms = Some(now_ms);
            let opened = if self.trusted {
                VoxmapReader::open_trusted(&self.path)
            } else {
                VoxmapReader::open(&self.path)
            };
            self.reader = opened
                .map_err(|e| tracing::debug!(path = %self.path.display(), error = %e, "voxmap_open_failed"))
                .ok();
        }
        let reader = self.reader.as_mut()?;
        let read = match self.planes {
            Planes::Both => reader.read_into(&mut self.buf),
            Planes::Occupancy => reader.read_occupancy_into(&mut self.buf),
        };
        match read {
            Ok(ReadStatus::Fresh) => {
                self.advanced_ms = Some(now_ms);
                Some(&self.buf)
            }
            Ok(ReadStatus::Stale | ReadStatus::Torn) => None,
            Err(e) => {
                tracing::debug!(path = %self.path.display(), error = %e, "voxmap_read_failed");
                self.reader = None;
                None
            }
        }
    }

    /// As [`Follower::read`], handing a new publication out by swapping it
    /// with `spare` (`true`); `spare`'s buffers are read into next time.
    pub fn take_fresh(&mut self, now_ms: u64, spare: &mut VoxSnapshot) -> bool {
        if self.read(now_ms).is_none() {
            return false;
        }
        std::mem::swap(&mut self.buf, spare);
        // The reader tells an unchanged file by the guard the buffer last
        // read: keep it naming the publication just handed out, so the same
        // one is not copied again.
        self.buf.valid = true;
        self.buf.seq = spare.seq;
        true
    }

    /// The file is open and its `seq` advanced within [`STALE_MS`] of
    /// `now_ms`.
    pub fn live(&self, now_ms: u64) -> bool {
        self.reader.is_some()
            && self
                .advanced_ms
                .is_some_and(|t| now_ms.saturating_sub(t) <= STALE_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{VoxTier, VoxmapMeta, VoxmapWriter, VOX_FREE};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const DIMS: [u16; 3] = [4, 4, 2];

    fn meta() -> VoxmapMeta {
        VoxmapMeta {
            stamp_ns: 1,
            res_m: 0.5,
            origin_cell: [0, 0, 0],
            dims: DIMS,
            map_from_body: [1.0, 2.0, -4.0, 1.0, 0.0, 0.0, 0.0],
            tier: VoxTier::Lidar3d,
        }
    }

    /// The map's path in a directory of its own under a tempdir only this
    /// process may write, as the plugin host lays it out.
    fn map_path(root: &tempfile::TempDir) -> PathBuf {
        std::fs::set_permissions(root.path(), PermissionsExt::from_mode(0o700)).unwrap();
        let dir = root.path().join("voxmap");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o750)).unwrap();
        dir.join("map-v1")
    }

    #[test]
    fn each_publication_is_read_once_and_handed_out_by_a_swap() {
        let root = tempfile::tempdir().unwrap();
        let path = map_path(&root);
        let mut w = VoxmapWriter::create(&path, DIMS, None).unwrap();
        let mut f = Follower::new(path, true, Planes::Both);
        assert!(f.read(0).is_none(), "nothing published yet");
        w.publish(&meta(), |occ, _| occ.fill(VOX_FREE)).unwrap();
        let seq = f.read(20).expect("the publication").seq;
        assert!(f.read(40).is_none(), "nothing new");
        w.publish(&meta(), |_, _| {}).unwrap();
        let mut spare = VoxSnapshot::default();
        assert!(f.take_fresh(60, &mut spare));
        assert!(spare.seq > seq && spare.esdf_dm.len() == spare.occupancy.len());
        assert!(!f.take_fresh(80, &mut VoxSnapshot::default()), "not again");
    }

    #[test]
    fn live_follows_the_seq_and_an_occupancy_follower_skips_the_distance_plane() {
        let root = tempfile::tempdir().unwrap();
        let path = map_path(&root);
        let mut w = VoxmapWriter::create(&path, DIMS, None).unwrap();
        w.publish(&meta(), |occ, _| occ.fill(VOX_FREE)).unwrap();
        let mut f = Follower::new(path, true, Planes::Occupancy);
        assert!(!f.live(0), "nothing read yet");
        let snap = f.read(1_000).expect("the publication");
        assert!(snap.esdf_dm.is_empty() && !snap.occupancy.is_empty());
        assert!(f.live(1_000 + STALE_MS));
        assert!(!f.live(1_001 + STALE_MS), "stale once the seq stops");
    }

    #[test]
    fn a_missing_file_is_retried_at_the_reopen_pace() {
        let root = tempfile::tempdir().unwrap();
        let path = map_path(&root);
        let mut f = Follower::new(path.clone(), true, Planes::Both);
        assert!(f.read(1_000).is_none());
        let mut w = VoxmapWriter::create(&path, DIMS, None).unwrap();
        w.publish(&meta(), |occ, _| occ.fill(VOX_FREE)).unwrap();
        assert!(f.read(1_000 + REOPEN_MS - 1).is_none(), "not reopened yet");
        assert!(f.read(1_000 + REOPEN_MS).is_some(), "reopened at the pace");
    }

    #[test]
    fn a_trusted_follower_refuses_a_directory_others_may_write() {
        let root = tempfile::tempdir().unwrap();
        let path = map_path(&root);
        let mut w = VoxmapWriter::create(&path, DIMS, None).unwrap();
        w.publish(&meta(), |occ, _| occ.fill(VOX_FREE)).unwrap();
        let dir = path.parent().unwrap().to_owned();
        std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o770)).unwrap();
        assert!(Follower::new(path.clone(), true, Planes::Both)
            .read(0)
            .is_none());
        assert!(Follower::new(path, false, Planes::Both).read(0).is_some());
    }
}
