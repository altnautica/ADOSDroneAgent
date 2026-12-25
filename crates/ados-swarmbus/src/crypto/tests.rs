use super::*;
use crate::beacon::{SwarmBeacon, BEACON_WIRE_LEN};

fn key() -> [u8; 32] {
    derive_fleet_key(Some(&[7u8; 64]))
}

/// The whole reason this derives from `/etc/drone.key`: two rigs holding the
/// same file must compute the same key, and a different file must not.
#[test]
fn the_same_shared_key_file_derives_the_same_fleet_key_on_both_rigs() {
    let drone_side = derive_fleet_key(Some(&[7u8; 64]));
    let ground_side = derive_fleet_key(Some(&[7u8; 64]));
    assert_eq!(drone_side, ground_side);
    // A different fleet's key file gives an unrelated key.
    assert_ne!(drone_side, derive_fleet_key(Some(&[8u8; 64])));
    // And the cold-start key is distinct from any bound key, but identical on
    // both rigs.
    assert_ne!(drone_side, derive_fleet_key(None));
    assert_eq!(derive_fleet_key(None), derive_fleet_key(None));
}

/// Domain separation: the same `/etc/drone.key` must not yield the hop
/// supervisor's presence-beacon key. Sharing one key across two planes would
/// let a captured frame from either be replayed into the other.
#[test]
fn the_swarm_key_is_domain_separated_from_the_hop_pair_key() {
    let shared = [3u8; 64];
    assert_ne!(
        derive_fleet_key(Some(&shared)),
        ados_link_model::hop::derive_pair_key(Some(&shared)),
        "the swarm and hop planes must not share a key"
    );
}

#[test]
fn a_sealed_beacon_round_trips() {
    let c = SwarmCipher::new(&key());
    let beacon = SwarmBeacon {
        slot: 3,
        lat: 129_716_000,
        ..SwarmBeacon::default()
    };
    let wire = c.seal(SwarmFrameKind::Beacon, &beacon.encode());
    let (kind, body) = c.open(&wire).expect("our own frame opens");
    assert_eq!(kind, SwarmFrameKind::Beacon);
    assert_eq!(SwarmBeacon::decode(&body), Some(beacon));
}

/// The full payload size is pinned, because it is what the airtime arithmetic
/// in [`crate::AIRTIME_BUDGET`] is computed from.
#[test]
fn the_sealed_beacon_payload_is_exactly_sixty_three_bytes() {
    let c = SwarmCipher::new(&key());
    let wire = c.seal(SwarmFrameKind::Beacon, &SwarmBeacon::default().encode());
    assert_eq!(PAYLOAD_OVERHEAD, 30);
    assert_eq!(wire.len(), BEACON_WIRE_LEN + PAYLOAD_OVERHEAD);
    assert_eq!(wire.len(), 63);
    // The nonce is a cleartext prefix; the tag is the trailing 16 bytes.
    assert_eq!(wire.len() - NONCE_LEN - TAG_LEN, BEACON_WIRE_LEN + 2);
}

/// A flipped bit anywhere in the payload must fail the tag. Sweeping every
/// byte catches an implementation that authenticates only part of the frame.
#[test]
fn a_tampered_payload_is_rejected_at_every_byte_position() {
    let c = SwarmCipher::new(&key());
    let wire = c.seal(SwarmFrameKind::Beacon, &SwarmBeacon::default().encode());
    for i in 0..wire.len() {
        let mut bad = wire.clone();
        bad[i] ^= 0x01;
        assert_eq!(
            c.open(&bad),
            Err(SealError::BadTag),
            "a flipped bit at offset {i} must not verify"
        );
    }
}

/// A frame from another fleet decrypts to nothing under our key. This is what
/// keeps two fleets on one channel from polluting each other's tables even
/// though the BPF's fleet word could be forged.
#[test]
fn a_frame_sealed_under_another_fleets_key_fails_the_tag() {
    let ours = SwarmCipher::new(&key());
    let theirs = SwarmCipher::new(&derive_fleet_key(Some(&[9u8; 64])));
    let wire = theirs.seal(SwarmFrameKind::Beacon, &SwarmBeacon::default().encode());
    assert_eq!(ours.open(&wire), Err(SealError::BadTag));
}

#[test]
fn a_payload_shorter_than_the_overhead_is_rejected_without_a_decrypt() {
    let c = SwarmCipher::new(&key());
    for len in 0..PAYLOAD_OVERHEAD {
        assert_eq!(c.open(&vec![0u8; len]), Err(SealError::TooShort));
    }
    // At exactly the overhead it is long enough to attempt, and fails the tag.
    assert_eq!(c.open(&[0u8; PAYLOAD_OVERHEAD]), Err(SealError::BadTag));
}

/// Version and kind are INSIDE the seal, so a wrong one is only reachable
/// through a validly-authenticated frame — which is exactly the "newer agent
/// in the fleet" case, and must be a clean reject rather than a mis-dispatch.
#[test]
fn an_authenticated_frame_with_an_unknown_version_or_kind_is_rejected() {
    let k = key();
    let c = SwarmCipher::new(&k);
    let raw = ChaCha20Poly1305::new(&Key::from(k));
    let nonce = [0u8; NONCE_LEN];

    let forge = |header: [u8; 2]| {
        let mut plaintext = header.to_vec();
        plaintext.extend_from_slice(&[0u8; BEACON_WIRE_LEN]);
        let sealed = raw
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &plaintext,
                    aad: &[],
                },
            )
            .unwrap();
        let mut wire = nonce.to_vec();
        wire.extend_from_slice(&sealed);
        wire
    };

    assert_eq!(
        c.open(&forge([1, SwarmFrameKind::Beacon as u8])),
        Err(SealError::BadVersion(1))
    );
    assert_eq!(
        c.open(&forge([SWARM_WIRE_VERSION, 99])),
        Err(SealError::UnknownKind(99))
    );
    // And the well-formed control case still opens, proving the forge helper
    // itself is sound.
    assert!(c
        .open(&forge([SWARM_WIRE_VERSION, SwarmFrameKind::Beacon as u8]))
        .is_ok());
}

/// Nonce reuse under a shared key is the one catastrophic failure of this
/// construction, so the counter must actually advance. Identical plaintext
/// sealed twice must produce different bytes.
#[test]
fn consecutive_seals_use_distinct_nonces() {
    let c = SwarmCipher::new(&key());
    let body = SwarmBeacon::default().encode();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..64 {
        let wire = c.seal(SwarmFrameKind::Beacon, &body);
        assert!(
            seen.insert(wire[..NONCE_LEN].to_vec()),
            "a nonce repeated within one process"
        );
        // Every one of them still opens.
        assert!(c.open(&wire).is_ok());
    }
    // Two ciphers in one process draw different prefixes, so two nodes on one
    // key do not collide either.
    let d = SwarmCipher::new(&key());
    assert_ne!(
        c.seal(SwarmFrameKind::Beacon, &body)[..8],
        d.seal(SwarmFrameKind::Beacon, &body)[..8]
    );
}

/// The resolver itself, against a real file: an absent file is the unbound
/// cold-start key, a wrong-length file is refused outright, and only a whole
/// key file derives a bound key.
#[test]
fn fleet_key_at_derives_only_from_a_whole_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("drone.key");
    assert_eq!(fleet_key_at(&path), Some((derive_fleet_key(None), false)));
    std::fs::write(&path, [7u8; 32]).unwrap();
    assert_eq!(
        fleet_key_at(&path),
        None,
        "a truncated file is neither a key nor the unbound state"
    );
    std::fs::write(&path, [7u8; 64]).unwrap();
    assert_eq!(fleet_key_at(&path), Some((key(), true)));
}

/// A bind or pair rewrites the key file under a running bus. The watch must
/// report the new key so the bus rebuilds its cipher, and a cipher built from
/// it must read peers on the new key and stop reading the old one.
#[test]
fn the_key_watch_reports_a_rewritten_key_file_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("drone.key");
    let mut watch = FleetKeyWatch::new(&path).expect("absent file is the unbound state");
    assert_eq!(watch.key(), &derive_fleet_key(None), "unbound: cold start");
    assert_eq!(watch.poll(), None, "nothing changed");

    std::fs::write(&path, [7u8; 64]).unwrap();
    assert_eq!(watch.poll(), Some(key()), "the bind landed");
    assert_eq!(watch.poll(), None, "reported once");

    std::fs::write(&path, [9u8; 64]).unwrap();
    let rotated = watch.poll().expect("a re-pair is a change");
    let rebuilt = SwarmCipher::new(&rotated);
    let peer_new = SwarmCipher::new(&derive_fleet_key(Some(&[9u8; 64])));
    let peer_old = SwarmCipher::new(&key());
    let body = SwarmBeacon::default().encode();
    assert!(rebuilt
        .open(&peer_new.seal(SwarmFrameKind::Beacon, &body))
        .is_ok());
    assert_eq!(
        rebuilt.open(&peer_old.seal(SwarmFrameKind::Beacon, &body)),
        Err(SealError::BadTag)
    );

    // A bound bus never falls back to the public cold-start key, whether the
    // file vanishes or is caught mid-rewrite.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(watch.poll(), None, "key removed: the bound key is kept");
    std::fs::write(&path, [9u8; 10]).unwrap();
    assert_eq!(watch.poll(), None, "half-written: the bound key is kept");
    assert_eq!(watch.key(), &rotated);
    assert!(watch.bound());
}

/// The nonce read off the wire is exactly the one the sender sealed under, and
/// only the sealing cipher recognises it as its own.
#[test]
fn the_sender_nonce_identifies_its_cipher_and_counts_up() {
    let a = SwarmCipher::new(&key());
    let b = SwarmCipher::new(&key());
    let body = SwarmBeacon::default().encode();
    let first = SenderNonce::from_wire(&a.seal(SwarmFrameKind::Beacon, &body)).unwrap();
    let second = SenderNonce::from_wire(&a.seal(SwarmFrameKind::Beacon, &body)).unwrap();
    assert_eq!(first.prefix, second.prefix);
    assert_eq!(second.counter, first.counter + 1);
    assert!(a.is_own(&first));
    assert!(!b.is_own(&first), "another node on the same key is not us");
    assert_eq!(SenderNonce::from_wire(&[0u8; NONCE_LEN - 1]), None);
}

/// Re-keying keeps the sender's identity and continues its counter, so peers
/// that re-keyed alongside it see the next frame of the same run, and no
/// nonce is reused.
#[test]
fn a_rekeyed_cipher_keeps_its_prefix_and_continues_its_counter() {
    let old = SwarmCipher::new(&key());
    let body = SwarmBeacon::default().encode();
    let last = SenderNonce::from_wire(&old.seal(SwarmFrameKind::Beacon, &body)).unwrap();

    let new_key = derive_fleet_key(Some(&[9u8; 64]));
    let rekeyed = old.rekeyed(&new_key);
    let wire = rekeyed.seal(SwarmFrameKind::Beacon, &body);
    let next = SenderNonce::from_wire(&wire).unwrap();
    assert_eq!(next.prefix, last.prefix);
    assert_eq!(next.counter, last.counter + 1);
    assert!(rekeyed.is_own(&next));
    assert!(
        SwarmCipher::new(&new_key).open(&wire).is_ok(),
        "sealed under the new key"
    );
    assert_eq!(old.open(&wire), Err(SealError::BadTag));
}
