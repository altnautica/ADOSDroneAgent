use super::*;
use ados_protocol::mavlink::ardupilotmega::{HEARTBEAT_DATA, SETUP_SIGNING_DATA};
use ados_protocol::mavlink::{self, MavHeader};

const OLD: Key = [1; 32];
const NEW: Key = [2; 32];
const THIRD: Key = [3; 32];

fn frame(system_id: u8, msg: &MavMessage) -> Vec<u8> {
    let h = MavHeader {
        system_id,
        component_id: 191,
        sequence: 4,
    };
    mavlink::serialize_v2(h, msg).unwrap()
}

fn heartbeat() -> Vec<u8> {
    frame(1, &MavMessage::HEARTBEAT(HEARTBEAT_DATA::default()))
}

fn setup_signing() -> Vec<u8> {
    let secret_key = [9; 32];
    frame(
        255,
        &MavMessage::SETUP_SIGNING(SETUP_SIGNING_DATA {
            secret_key,
            ..SETUP_SIGNING_DATA::default()
        }),
    )
}

/// A HEARTBEAT from the FC, signed with `key`.
fn fc_signs(key: &Key) -> Vec<u8> {
    let mut out = Vec::new();
    push_signed(&mut out, &heartbeat(), key, 0, 1);
    out
}

fn key_file(dir: &Path) -> PathBuf {
    dir.join(KEY_FILE)
}

fn store(dir: &Path, current: Option<Key>, pending: Option<Key>) {
    NodeKeys { current, pending }.save(&key_file(dir)).unwrap();
}

/// The signer over `dir`, as a starting router builds it.
fn started(dir: &Path) -> AgentSigning {
    let s = AgentSigning::new(true, key_file(dir), dir.join("state").join("ts"));
    s.refresh(SystemTime::now());
    s
}

/// Whether `s` signs a frame with `key`.
fn signs_with(s: &AgentSigning, key: &Key) -> bool {
    signed_with(&s.sign(&heartbeat()), key)
}

fn ts_of(frame: &[u8]) -> u64 {
    let t = frame.len() - 12;
    let mut b = [0u8; 8];
    b[..6].copy_from_slice(&frame[t..t + 6]);
    u64::from_le_bytes(b)
}

#[test]
fn agent_signs_with_link_id_2() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), None);
    let s = started(dir.path());
    assert_eq!(s.state(), "active");
    let plain = heartbeat();
    let signed = s.sign(&plain);
    assert_eq!(signed.len(), plain.len() + SIGNATURE_LEN);
    assert!(mavlink::frame_checksum_ok(&signed));
    assert_eq!(signed[signed.len() - SIGNATURE_LEN], AGENT_LINK_ID);
    assert!(signed_with(&signed, &OLD));
    // Only the signed flag changed in the header.
    let mut header = plain[..10].to_vec();
    header[2] |= IFLAG_SIGNED;
    assert_eq!(&signed[..10], header.as_slice());
}

#[test]
fn off_or_keyless_leaves_frames_unsigned() {
    let dir = tempfile::tempdir().unwrap();
    let keyless = started(dir.path());
    assert_eq!(keyless.state(), "no_key");
    assert!(!keyless.accepted());
    assert_eq!(*keyless.sign(&heartbeat()), *heartbeat());

    store(dir.path(), Some(OLD), None);
    let off = AgentSigning::new(false, key_file(dir.path()), dir.path().join("t"));
    off.refresh(SystemTime::now());
    assert_eq!(off.state(), "off");
    assert_eq!(*off.sign(&heartbeat()), *heartbeat());
}

#[test]
fn every_unsigned_frame_of_a_write_is_signed_and_nothing_else_changes() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), None);
    let s = started(dir.path());
    let foreign = fc_signs(&THIRD);
    let mut damaged = heartbeat();
    damaged[12] ^= 0xFF;
    let tail = [0xFD, 0x09, 0x00];
    let write = [&heartbeat()[..], &foreign, &damaged, &heartbeat(), &tail].concat();

    let out = s.sign(&write).into_owned();
    let mut frames = Frames::new(&out);
    let got: Vec<&[u8]> = frames.by_ref().collect();
    assert_eq!(got.len(), 4);
    assert!(signed_with(got[0], &OLD));
    assert_eq!(got[1], foreign, "a signed frame passes unchanged");
    assert_eq!(
        got[2], damaged,
        "a damaged frame is not made to look intact"
    );
    assert!(signed_with(got[3], &OLD));
    assert!(ts_of(got[3]) > ts_of(got[0]));
    assert_eq!(frames.rest(), tail);
}

#[test]
fn deleting_the_key_stops_signing() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), None);
    let s = started(dir.path());
    assert!(s.accepted());
    std::fs::remove_file(key_file(dir.path())).unwrap();
    s.refresh(SystemTime::now());
    assert_eq!(s.state(), "no_key");
}

/// The control plane staged a key, sent it and died. Whether or not the FC
/// took it, the node still signs with the key the FC uses, across a restart
/// of the router too.
#[test]
fn an_interrupted_rotation_leaves_a_working_key() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), Some(NEW));

    // The FC never got it.
    let s = started(dir.path());
    s.observe(&fc_signs(&OLD));
    assert!(signs_with(&s, &OLD));

    // The FC took it.
    s.observe(&fc_signs(&NEW));
    assert!(signs_with(&s, &NEW));
    assert!(s.accepted());

    // A restart before the proof reached the file learns it again.
    let restarted = started(dir.path());
    assert!(signs_with(&restarted, &OLD));
    restarted.observe(&fc_signs(&NEW));
    assert!(signs_with(&restarted, &NEW));

    // The next refresh stores it, so later restarts sign with it at once.
    restarted.refresh(SystemTime::now());
    assert!(signs_with(&started(dir.path()), &NEW));
}

#[test]
fn an_interrupted_first_enrolment_starts_signing_once_the_fc_does() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let far_ahead = now_10us(SystemTime::now()) + 1_000 * RESTART_MARGIN;
    std::fs::write(state.join("ts"), far_ahead.to_string()).unwrap();
    store(dir.path(), None, Some(NEW));
    let s = started(dir.path());
    assert_eq!(s.state(), "no_key");
    assert_eq!(*s.sign(&heartbeat()), *heartbeat());
    s.observe(&fc_signs(&NEW));
    assert_eq!(s.state(), "active");
    let signed = s.sign(&heartbeat()).into_owned();
    assert!(signed_with(&signed, &NEW));
    assert!(
        ts_of(&signed) > far_ahead,
        "never below what was used before"
    );
}

#[test]
fn a_second_rotation_does_not_lose_a_proven_key() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), Some(NEW));
    let s = started(dir.path());
    s.observe(&fc_signs(&NEW));
    // The next rotation stages its key over the only stored copy of the one
    // in use, before the router stored the proof.
    store(dir.path(), Some(OLD), Some(THIRD));
    s.refresh(SystemTime::now());
    assert!(signs_with(&s, &NEW));
    let stored = NodeKeys::load(&key_file(dir.path()));
    assert_eq!((stored.current, stored.pending), (Some(NEW), Some(THIRD)));
}

#[test]
fn a_key_deleted_after_its_proof_stays_deleted() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), Some(NEW));
    let s = started(dir.path());
    s.observe(&fc_signs(&NEW));
    store(dir.path(), None, None);
    s.refresh(SystemTime::now());
    assert_eq!(s.state(), "no_key");
    assert!(!key_file(dir.path()).exists());
}

/// The frame that carries a new key goes out signed with the old one, which an
/// enforcing FC requires, and the staged key is at hand for the FC's answer.
#[test]
fn sending_a_new_key_signs_it_with_the_old_and_loads_the_staged_one() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), None);
    let s = started(dir.path());
    store(dir.path(), Some(OLD), Some(NEW));
    assert!(signed_with(&s.sign(&setup_signing()), &OLD));
    s.observe(&fc_signs(&NEW));
    assert!(signs_with(&s, &NEW));
}

#[test]
fn an_fc_signing_with_another_key_is_not_accepted() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), None);
    let s = started(dir.path());
    assert!(s.accepted());
    s.observe(&fc_signs(&THIRD));
    assert!(!s.accepted());
    s.observe(&fc_signs(&OLD));
    assert!(s.accepted());
    s.observe(&fc_signs(&THIRD));
    store(dir.path(), Some(THIRD), None);
    s.refresh(SystemTime::now());
    assert!(s.accepted(), "a new key is judged afresh");
}

#[test]
fn a_key_on_its_way_to_the_fc_is_stripped_from_a_relayed_write() {
    let write = [heartbeat(), setup_signing(), heartbeat()].concat();
    assert_eq!(*strip_setup(&write), *[heartbeat(), heartbeat()].concat());
    assert!(strip_setup(&setup_signing()).is_empty());
    assert!(matches!(strip_setup(&heartbeat()), Cow::Borrowed(_)));
}

#[test]
fn timestamp_monotonic_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    store(dir.path(), Some(OLD), None);
    let now = SystemTime::now();
    let first = started(dir.path());
    let a = ts_of(&first.sign_at(&heartbeat(), now));
    let b = ts_of(&first.sign_at(&heartbeat(), now));
    assert!(b > a);
    first.persist();
    // A restart whose wall clock went backwards.
    let past = now - Duration::from_secs(60);
    let second = AgentSigning::new(true, key_file(dir.path()), dir.path().join("state/ts"));
    second.refresh(past);
    let c = ts_of(&second.sign_at(&heartbeat(), past));
    assert!(c >= b + RESTART_MARGIN);
    assert_eq!(start_timestamp(None, 5), 5);
    assert_eq!(start_timestamp(Some(1), 5), 1 + RESTART_MARGIN);
}
