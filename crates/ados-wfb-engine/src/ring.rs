//! Reorder window of a receiver: up to 40 FEC blocks in flight.
//!
//! Fragments of the oldest block are delivered as soon as they arrive without
//! a gap. A younger block that gathers `k` fragments flushes every older block
//! (delivering what each holds) and is then completed, rebuilding missing data
//! fragments from parity. When the window is full the oldest block is flushed
//! to make room. The first copy of a fragment wins; later copies are ignored,
//! as are fragments of blocks already delivered.

use crate::fec::{Fec, FecError};
use crate::stats::RxStats;
use crate::wire::{FLAG_FEC_ONLY, MAX_PAYLOAD_SIZE, PACKET_HEADER_LEN};

/// Blocks the window holds.
pub(crate) const RX_RING_SIZE: usize = 40;

struct Item {
    block_idx: u64,
    /// Plaintext per fragment index; meaningful where `present` is set, and
    /// for missing primaries after a rebuild.
    fragments: Vec<Vec<u8>>,
    present: Vec<bool>,
    /// Next primary to deliver.
    to_send: usize,
    /// Fragments held.
    held: usize,
}

pub(crate) struct Ring {
    fec: Fec,
    items: Vec<Item>,
    front: usize,
    alloc: usize,
    last_known_block: Option<u64>,
    /// Sequence number of the last delivered fragment, for loss accounting.
    seq: u32,
    /// Spare buffers swapped with rebuilt fragments.
    rebuilt: Vec<Vec<u8>>,
}

impl Ring {
    pub(crate) fn new(k: u8, n: u8) -> Result<Self, FecError> {
        let fec = Fec::new(k, n)?;
        let n = fec.n();
        let items = (0..RX_RING_SIZE)
            .map(|_| Item {
                block_idx: 0,
                fragments: vec![Vec::new(); n],
                present: vec![false; n],
                to_send: 0,
                held: 0,
            })
            .collect();
        Ok(Self {
            rebuilt: vec![Vec::new(); n - fec.k()],
            fec,
            items,
            front: 0,
            alloc: 0,
            last_known_block: None,
            seq: 0,
        })
    }

    pub(crate) fn n(&self) -> usize {
        self.fec.n()
    }

    /// Takes one decrypted fragment, swapping its buffer out of `plain`.
    /// `fragment_idx` must be below `n`.
    pub(crate) fn push(
        &mut self,
        block_idx: u64,
        fragment_idx: usize,
        plain: &mut Vec<u8>,
        stats: &mut RxStats,
        out: &mut Vec<Vec<u8>>,
    ) {
        let k = self.fec.k();
        let Some(ring_idx) = self.block_ring_idx(block_idx, stats, out) else {
            return;
        };
        let item = &mut self.items[ring_idx];
        if item.present[fragment_idx] {
            return;
        }
        std::mem::swap(&mut item.fragments[fragment_idx], plain);
        item.present[fragment_idx] = true;
        item.held += 1;

        if ring_idx == self.front {
            let item = &mut self.items[ring_idx];
            while item.to_send < k && item.present[item.to_send] {
                deliver(item, item.to_send, k, &mut self.seq, stats, out);
                item.to_send += 1;
            }
            if item.to_send == k {
                self.pop_front();
                return;
            }
        }

        let item = &self.items[ring_idx];
        if item.to_send < k && item.held == k {
            while self.front != ring_idx {
                self.flush_front(stats, out);
                self.pop_front();
            }
            let item = &self.items[ring_idx];
            if (item.to_send..k).any(|f| !item.present[f]) {
                stats.fec_recovered += self.rebuild(ring_idx) as u64;
            }
            let item = &mut self.items[ring_idx];
            while item.to_send < k {
                deliver(item, item.to_send, k, &mut self.seq, stats, out);
                item.to_send += 1;
            }
            self.pop_front();
        }
    }

    /// Ring slot of `block_idx`, opening slots for it (and any skipped blocks)
    /// when it is new; `None` for blocks already delivered.
    fn block_ring_idx(
        &mut self,
        block_idx: u64,
        stats: &mut RxStats,
        out: &mut Vec<Vec<u8>>,
    ) -> Option<usize> {
        for c in 0..self.alloc {
            let i = (self.front + c) % RX_RING_SIZE;
            if self.items[i].block_idx == block_idx {
                return Some(i);
            }
        }
        let new_blocks = match self.last_known_block {
            Some(last) if block_idx <= last => return None,
            Some(last) => (block_idx - last).min(RX_RING_SIZE as u64) as usize,
            None => 1,
        };
        self.last_known_block = Some(block_idx);
        let mut ring_idx = self.front;
        for i in 0..new_blocks {
            ring_idx = self.ring_push(stats, out);
            let item = &mut self.items[ring_idx];
            item.block_idx = block_idx + (i + 1 - new_blocks) as u64;
            item.to_send = 0;
            item.held = 0;
            item.present.fill(false);
        }
        Some(ring_idx)
    }

    fn ring_push(&mut self, stats: &mut RxStats, out: &mut Vec<Vec<u8>>) -> usize {
        if self.alloc < RX_RING_SIZE {
            let idx = (self.front + self.alloc) % RX_RING_SIZE;
            self.alloc += 1;
            return idx;
        }
        stats.block_overrides += 1;
        self.flush_front(stats, out);
        let idx = self.front;
        self.front = (self.front + 1) % RX_RING_SIZE;
        idx
    }

    /// Delivers the remaining held primaries of the oldest block.
    fn flush_front(&mut self, stats: &mut RxStats, out: &mut Vec<Vec<u8>>) {
        let k = self.fec.k();
        let item = &mut self.items[self.front];
        for f in item.to_send..k {
            if item.present[f] {
                deliver(item, f, k, &mut self.seq, stats, out);
            }
        }
    }

    fn pop_front(&mut self) {
        self.front = (self.front + 1) % RX_RING_SIZE;
        self.alloc -= 1;
    }

    /// Rebuilds the missing primaries of a block holding `k` fragments, using
    /// parity fragments in ascending order. Returns how many were rebuilt.
    fn rebuild(&mut self, ring_idx: usize) -> usize {
        let (k, n) = (self.fec.k(), self.fec.n());
        let item = &mut self.items[ring_idx];
        let mut index = Vec::with_capacity(k);
        let mut missing = Vec::new();
        let mut next_parity = k;
        let mut sz = 0;
        for i in 0..k {
            if item.present[i] {
                index.push(i);
                continue;
            }
            while next_parity < n && !item.present[next_parity] {
                next_parity += 1;
            }
            // `k` fragments are held, so a parity fragment exists for each gap.
            sz = sz.max(item.fragments[next_parity].len());
            index.push(next_parity);
            missing.push(i);
            next_parity += 1;
        }
        let inputs: Vec<&[u8]> = index
            .iter()
            .map(|&i| item.fragments[i].as_slice())
            .collect();
        self.fec
            .decode(&inputs, &index, &mut self.rebuilt[..missing.len()], sz)
            .expect("index set built from held fragments");
        for (slot, &primary) in missing.iter().enumerate() {
            std::mem::swap(&mut item.fragments[primary], &mut self.rebuilt[slot]);
        }
        missing.len()
    }
}

/// Delivers primary `f` of `item`: loss accounting, then the payload unless the
/// fragment only closed its block.
fn deliver(
    item: &Item,
    f: usize,
    k: usize,
    seq: &mut u32,
    stats: &mut RxStats,
    out: &mut Vec<Vec<u8>>,
) {
    let frag = &item.fragments[f];
    let flags = frag[0];
    let size = usize::from(u16::from_be_bytes([frag[1], frag[2]]));
    // Sequence numbers are block_idx * k + f, kept modulo 2^32.
    let packet_seq = (item.block_idx as u32)
        .wrapping_mul(k as u32)
        .wrapping_add(f as u32);
    if packet_seq > seq.wrapping_add(1) && *seq > 0 {
        stats.packets_lost += u64::from(packet_seq.wrapping_sub(*seq).wrapping_sub(1));
    }
    *seq = packet_seq;

    if size > MAX_PAYLOAD_SIZE {
        stats.packets_bad += 1;
    } else if flags & FLAG_FEC_ONLY == 0 {
        let body = &frag[PACKET_HEADER_LEN..];
        let mut payload = body[..size.min(body.len())].to_vec();
        // A size beyond the fragment reads as zero padding.
        payload.resize(size, 0);
        stats.packets_outgoing += 1;
        stats.bytes_outgoing += size as u64;
        out.push(payload);
    }
}
