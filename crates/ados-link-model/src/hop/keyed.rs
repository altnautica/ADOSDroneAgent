//! Keyed fast hopping: both ends of a userspace-radio link walk the same
//! pseudo-random channel order, one channel per slot, without announcing each
//! hop. Every round visits each channel of the hop set once, in an order a
//! SipHash-2-4-keyed Fisher-Yates shuffle draws from the round number. The key
//! comes from the hop pair key, so only the paired peer can follow the order.
//!
//! Slots count on the drone's slot clock (the RadioCaps `tsf_us`); the ground
//! reads that clock through the offset its RadioCaps exchange measured. Both
//! ends leave the rendezvous channel on the same slot, [`START_LEAD`] after
//! each has told the other that it hears it.

use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// `video.wfb.hop_mode` value that runs keyed hopping.
pub const HOP_MODE_KEYED: &str = "keyed";
/// Shortest and longest slot the hopper accepts, milliseconds.
pub const SLOT_MS_MIN: u16 = 10;
pub const SLOT_MS_MAX: u16 = 1_000;
/// Hopping starts at least this long after both ends are ready, so the
/// advertisement that says so has several repeats to get through.
pub const START_LEAD: Duration = Duration::from_millis(500);

/// SipHash-2-4 of `msg` under the 128-bit `key`.
pub fn siphash24(key: &[u8; 16], msg: &[u8]) -> u64 {
    let k0 = u64::from_le_bytes(key[..8].try_into().expect("half of 16 bytes is 8"));
    let k1 = u64::from_le_bytes(key[8..].try_into().expect("half of 16 bytes is 8"));
    let mut v = [
        k0 ^ 0x736f_6d65_7073_6575,
        k1 ^ 0x646f_7261_6e64_6f6d,
        k0 ^ 0x6c79_6765_6e65_7261,
        k1 ^ 0x7465_6462_7974_6573,
    ];
    fn round(v: &mut [u64; 4]) {
        v[0] = v[0].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(13) ^ v[0];
        v[0] = v[0].rotate_left(32);
        v[2] = v[2].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(16) ^ v[2];
        v[0] = v[0].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(21) ^ v[0];
        v[2] = v[2].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(17) ^ v[2];
        v[2] = v[2].rotate_left(32);
    }
    let mut compress = |m: u64| {
        v[3] ^= m;
        round(&mut v);
        round(&mut v);
        v[0] ^= m;
    };
    let (chunks, rest) = msg.as_chunks::<8>();
    for c in chunks {
        compress(u64::from_le_bytes(*c));
    }
    let mut last = [0u8; 8];
    last[..rest.len()].copy_from_slice(rest);
    last[7] = msg.len() as u8;
    compress(u64::from_le_bytes(last));
    v[2] ^= 0xff;
    for _ in 0..4 {
        round(&mut v);
    }
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

/// The schedule key for a hop pair key.
pub fn schedule_key(pair_key: &[u8; 32]) -> [u8; 16] {
    let mut h = Sha256::new();
    h.update(b"ados/wfb/hop-keyed/v1\n");
    h.update(pair_key);
    h.finalize()[..16].try_into().expect("16 of 32 bytes")
}

/// The keyed channel order over a hop set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyedSchedule {
    key: [u8; 16],
    set: Vec<u8>,
    slot_us: u64,
}

impl KeyedSchedule {
    /// A schedule over `set` (deduplicated, sorted, so both ends agree on the
    /// base order whatever order the config lists) with `slot_ms` slots,
    /// clamped to [`SLOT_MS_MIN`]..=[`SLOT_MS_MAX`]. `None` with fewer than two
    /// channels: there is nothing to hop between.
    pub fn new(key: [u8; 16], set: &[u8], slot_ms: u16) -> Option<Self> {
        let mut set = set.to_vec();
        set.sort_unstable();
        set.dedup();
        (set.len() >= 2).then(|| Self {
            key,
            set,
            slot_us: u64::from(slot_ms.clamp(SLOT_MS_MIN, SLOT_MS_MAX)) * 1_000,
        })
    }

    pub fn slot_us(&self) -> u64 {
        self.slot_us
    }

    pub fn channels(&self) -> &[u8] {
        &self.set
    }

    /// The slot a slot-clock reading falls in.
    pub fn slot_at(&self, clock_us: u64) -> u64 {
        clock_us / self.slot_us
    }

    /// How long `slot` still lasts at `clock_us`: zero once it is over, so a
    /// retune that ran into the next slot is followed by that slot's at once.
    pub fn until_end(&self, slot: u64, clock_us: u64) -> Duration {
        Duration::from_micros(((slot + 1) * self.slot_us).saturating_sub(clock_us))
    }

    /// The slot clock at which hopping starts for ends ready at `ready_us`:
    /// the first slot boundary at least [`START_LEAD`] later.
    pub fn start_us(&self, ready_us: u64) -> u64 {
        (ready_us + START_LEAD.as_micros() as u64).next_multiple_of(self.slot_us)
    }

    /// The channel of `slot`.
    pub fn channel(&self, slot: u64) -> u8 {
        let n = self.set.len() as u64;
        self.round_order(slot / n)[(slot % n) as usize]
    }

    /// The channel order of one round: a Fisher-Yates shuffle whose draw for
    /// position `i` is SipHash-2-4 of `(round, i)` modulo `i + 1`.
    pub fn round_order(&self, round: u64) -> Vec<u8> {
        let mut order = self.set.clone();
        let mut msg = [0u8; 9];
        msg[..8].copy_from_slice(&round.to_le_bytes());
        for i in (1..order.len()).rev() {
            msg[8] = i as u8;
            let j = (siphash24(&self.key, &msg) % (i as u64 + 1)) as usize;
            order.swap(i, j);
        }
        order
    }
}

/// What an end does with its radio now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyedPhase {
    /// Stay on the rendezvous channel; hopping starts after the given time,
    /// if both ends are ready.
    Home(Option<Duration>),
    /// Follow the schedule.
    Hop,
}

/// One end's start rule, the same on the drone and the ground.
#[derive(Debug, Default)]
pub struct KeyedStart {
    /// The readiness acted on and the slot clock it starts hopping at.
    armed: Option<(Instant, u64)>,
    hopping: bool,
}

impl KeyedStart {
    /// Advance at `now`, when the drone's slot clock reads `clock_us`.
    /// `ready` is when both ends became ready
    /// ([`CapsExchange::keyed_ready_at`](super::caps::CapsExchange::keyed_ready_at));
    /// a new one starts over from the rendezvous channel, as the peer does.
    pub fn step(
        &mut self,
        schedule: &KeyedSchedule,
        now: Instant,
        clock_us: u64,
        ready: Option<Instant>,
    ) -> KeyedPhase {
        let Some(ready) = ready else {
            *self = Self::default();
            return KeyedPhase::Home(None);
        };
        let start_us = match self.armed {
            Some((at, start_us)) if at == ready => start_us,
            _ => {
                let since = now.saturating_duration_since(ready).as_micros() as u64;
                let start_us = schedule.start_us(clock_us.saturating_sub(since));
                self.armed = Some((ready, start_us));
                self.hopping = false;
                start_us
            }
        };
        self.hopping |= clock_us >= start_us;
        if self.hopping {
            KeyedPhase::Hop
        } else {
            KeyedPhase::Home(Some(Duration::from_micros(start_us - clock_us)))
        }
    }
}

#[cfg(test)]
#[path = "keyed_tests.rs"]
mod tests;
