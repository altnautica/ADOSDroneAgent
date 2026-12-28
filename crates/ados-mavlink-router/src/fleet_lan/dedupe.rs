//! One copy of each frame from a drone heard over two links.
//!
//! A drone on the hotspot and on the radio sends every frame twice. The first
//! copy to arrive is published and the other dropped, by the drone's fleet slot
//! and the sender's `(system id, component id, sequence)` in it.
//!
//! The sequence is one byte, so it comes round again within seconds on a busy
//! stream. The frame's checksum is compared as well, and a copy counts only
//! when it came over the other link, so a wrapped sequence costs no frame.
//!
//! Every frame from a drone passes here, so this is also where it is recorded
//! what the drones were heard as ([`SystemIds`]).

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use ados_protocol::mavlink::{header_len, sys_comp};

use super::ids::SystemIds;

/// How long after the first copy a second one can still arrive: well past the
/// radio's batching and recovery delay.
const WINDOW: Duration = Duration::from_secs(1);

/// Senders tracked at once. Two dozen aircraft with several components each
/// stay far below it; a corrupt stream cannot grow the table past it.
const MAX_SENDERS: usize = 256;

/// The link a frame arrived over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bearer {
    Wifi,
    Radio,
}

#[derive(Debug, Clone, Copy)]
struct Seen {
    checksum: [u8; 2],
    bearer: Bearer,
    at: Instant,
}

/// The last frame seen at each sequence number of one sender.
struct Sender {
    by_seq: Box<[Option<Seen>; 256]>,
    heard: Instant,
}

/// The frames seen lately, per sender.
#[derive(Default)]
pub struct Dedupe {
    /// By slot and the sender's `(system, component)` id.
    senders: HashMap<(u8, (u8, u8)), Sender>,
    /// When the last frame of each slot's drone came over the radio, a copy or
    /// not.
    radio_heard: BTreeMap<u8, Instant>,
    pub(super) ids: SystemIds,
}

impl Dedupe {
    /// Record `frame` of the drone on `slot` as heard over `bearer` at `now`; true when the same frame
    /// already arrived over the other link. Bytes that are not a whole frame
    /// are never a duplicate.
    pub fn is_duplicate(&mut self, slot: u8, bearer: Bearer, frame: &[u8], now: Instant) -> bool {
        let Some((sender, seq, checksum)) = fingerprint(frame) else {
            return false;
        };
        self.ids.note(slot, frame, now);
        if bearer == Bearer::Radio {
            self.radio_heard.insert(slot, now);
        }
        let key = (slot, sender);
        if !self.senders.contains_key(&key) && self.senders.len() >= MAX_SENDERS {
            self.senders
                .retain(|_, s| now.saturating_duration_since(s.heard) <= WINDOW);
            if self.senders.len() >= MAX_SENDERS {
                return false;
            }
        }
        let sender = self.senders.entry(key).or_insert_with(|| Sender {
            by_seq: Box::new([None; 256]),
            heard: now,
        });
        sender.heard = now;
        let seen = &mut sender.by_seq[usize::from(seq)];
        if seen.is_some_and(|s| {
            s.bearer != bearer
                && s.checksum == checksum
                && now.saturating_duration_since(s.at) <= WINDOW
        }) {
            return true;
        }
        *seen = Some(Seen {
            checksum,
            bearer,
            at: now,
        });
        false
    }

    /// How long ago a frame of the drone on `slot` came over the radio; `None`
    /// when none did.
    pub(super) fn radio_silence(&self, slot: u8, now: Instant) -> Option<Duration> {
        let at = self.radio_heard.get(&slot)?;
        Some(now.saturating_duration_since(*at))
    }
}

/// `((system, component), sequence, checksum)` of the frame at `frame[0]`.
fn fingerprint(frame: &[u8]) -> Option<((u8, u8), u8, [u8; 2])> {
    let key = sys_comp(frame)?;
    let header = header_len(frame)?;
    // The sequence precedes the system id: v1 has a 6-byte header, v2 a 10-byte one.
    let seq = frame[if header == 6 { 2 } else { 4 }];
    let end = header + usize::from(frame[1]);
    let checksum = frame.get(end..end + 2)?.try_into().ok()?;
    Some((key, seq, checksum))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::mavlink::ardupilotmega::{MavMessage, ATTITUDE_DATA};
    use ados_protocol::mavlink::{serialize_v2, MavHeader};

    fn attitude(system_id: u8, sequence: u8, roll: f32) -> Vec<u8> {
        let header = MavHeader {
            system_id,
            component_id: 1,
            sequence,
        };
        let data = ATTITUDE_DATA {
            roll,
            ..Default::default()
        };
        serialize_v2(header, &MavMessage::ATTITUDE(data)).unwrap()
    }

    #[test]
    fn the_second_copy_is_dropped_whichever_link_was_first() {
        let mut d = Dedupe::default();
        let now = Instant::now();
        let later = now + Duration::from_millis(300);
        let (a, b) = (attitude(3, 9, 0.1), attitude(3, 10, 0.2));
        assert!(!d.is_duplicate(3, Bearer::Wifi, &a, now));
        assert!(d.is_duplicate(3, Bearer::Radio, &a, later));
        assert!(!d.is_duplicate(3, Bearer::Radio, &b, now));
        assert!(d.is_duplicate(3, Bearer::Wifi, &b, later));
        // A dropped copy still says that the radio hears the drone.
        assert_eq!(d.radio_silence(3, later), Some(later - now));
        assert_eq!(d.radio_silence(4, later), None);
    }

    #[test]
    fn a_wrapped_sequence_and_another_drone_are_not_copies() {
        let mut d = Dedupe::default();
        let now = Instant::now();
        assert!(!d.is_duplicate(3, Bearer::Wifi, &attitude(3, 9, 0.1), now));
        // 256 frames on: the same sequence, another reading.
        assert!(!d.is_duplicate(3, Bearer::Radio, &attitude(3, 9, 0.5), now));
        assert!(!d.is_duplicate(4, Bearer::Radio, &attitude(4, 9, 0.1), now));
        // One link repeating itself is the sender's business.
        assert!(!d.is_duplicate(4, Bearer::Radio, &attitude(4, 9, 0.1), now));
        // Past the window the same bytes are a new frame.
        assert!(!d.is_duplicate(
            4,
            Bearer::Wifi,
            &attitude(4, 9, 0.1),
            now + WINDOW + Duration::from_millis(1)
        ));
    }

    #[test]
    fn an_id_names_a_drone_only_while_no_other_used_it_lately() {
        let mut d = Dedupe::default();
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let beat = |id| {
            use ados_protocol::mavlink::ardupilotmega::{MavAutopilot, HEARTBEAT_DATA};
            let header = MavHeader {
                system_id: id,
                component_id: 1,
                sequence: 0,
            };
            let data = HEARTBEAT_DATA {
                autopilot: MavAutopilot::MAV_AUTOPILOT_ARDUPILOTMEGA,
                ..Default::default()
            };
            serialize_v2(header, &MavMessage::HEARTBEAT(data)).unwrap()
        };
        d.is_duplicate(1, Bearer::Radio, &beat(1), at(0));
        assert_eq!(d.ids.only_user(1, at(0)), Some(1));
        d.is_duplicate(2, Bearer::Wifi, &beat(1), at(1));
        assert_eq!(d.ids.only_user(1, at(1)), None);
        // Drone 2 takes its own number. Its old one stays in doubt for a while.
        d.is_duplicate(2, Bearer::Wifi, &beat(2), at(2));
        d.is_duplicate(1, Bearer::Radio, &beat(1), at(2));
        assert_eq!(d.ids.only_user(2, at(2)), Some(2));
        assert_eq!(d.ids.only_user(1, at(2)), None);
        assert_eq!(d.ids.of(1, at(2)).map(|(id, _)| id), Some(1));
        d.is_duplicate(1, Bearer::Radio, &beat(1), at(61));
        assert_eq!(d.ids.only_user(1, at(61)), Some(1));
        // An id its only user has left names nobody.
        d.is_duplicate(1, Bearer::Radio, &beat(9), at(62));
        assert_eq!(d.ids.only_user(1, at(62)), None);
    }

    #[test]
    fn a_stream_of_made_up_senders_cannot_grow_the_table() {
        let mut d = Dedupe::default();
        let now = Instant::now();
        let mut f = attitude(1, 0, 0.0);
        for i in 0..2_000u16 {
            [f[5], f[6]] = i.to_le_bytes();
            d.is_duplicate(1, Bearer::Radio, &f, now);
        }
        assert!(d.senders.len() <= MAX_SENDERS);
    }
}
