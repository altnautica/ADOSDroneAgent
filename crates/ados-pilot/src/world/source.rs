//! Reading the seam M file: [`VoxFeed`] runs a [`Follower`] on its own
//! thread so the control loop only swaps buffers.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ados_protocol::voxmap::{voxmap_path, Follower, Planes, VoxSnapshot};

/// How often the reader thread looks for a new publication, ms: a 10 Hz map
/// is handed on within a control tick of its publication.
pub const POLL_MS: u64 = 10;

/// The map Navigation publishes, both planes (the distance plane serves
/// [`super::VoxWorld::clearance`]), opened only from a trusted writer.
pub fn navigation_map() -> Follower {
    Follower::new(voxmap_path(), true, Planes::Both)
}

/// The newest publication not yet taken, and a used buffer to read into.
#[derive(Default)]
struct Slot {
    fresh: Option<VoxSnapshot>,
    spare: Option<VoxSnapshot>,
}

/// A [`Follower`] polled on its own thread every [`POLL_MS`]. The control
/// loop takes the newest publication ([`VoxFeed::take`]) and gives the
/// buffers it no longer needs back ([`VoxFeed::recycle`]); both only move
/// pointers under the lock. The thread ends when the feed is dropped.
pub struct VoxFeed {
    slot: Arc<Mutex<Slot>>,
}

impl VoxFeed {
    /// Start polling `source` on a thread named `pilot-voxmap`.
    pub fn spawn(mut source: Follower) -> std::io::Result<Self> {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let shared = Arc::clone(&slot);
        std::thread::Builder::new()
            .name("pilot-voxmap".into())
            .spawn(move || {
                // Reopen pacing only: counted in polls, not read off a clock.
                let mut polls = 0u64;
                while Arc::strong_count(&shared) > 1 {
                    std::thread::sleep(Duration::from_millis(POLL_MS));
                    polls += 1;
                    let mut spare = lock(&shared).spare.take().unwrap_or_default();
                    if source.take_fresh(polls * POLL_MS, &mut spare) {
                        let mut s = lock(&shared);
                        // An untaken older map becomes the next spare.
                        if let Some(old) = s.fresh.replace(spare) {
                            s.spare = Some(old);
                        }
                    } else {
                        lock(&shared).spare.get_or_insert(spare);
                    }
                }
            })?;
        Ok(Self { slot })
    }

    /// The newest publication since the last take, if any.
    pub fn take(&self) -> Option<VoxSnapshot> {
        lock(&self.slot).fresh.take()
    }

    /// Hand back a buffer for the reader to fill.
    pub fn recycle(&self, buf: VoxSnapshot) {
        lock(&self.slot).spare = Some(buf);
    }
}

fn lock(slot: &Mutex<Slot>) -> std::sync::MutexGuard<'_, Slot> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}
