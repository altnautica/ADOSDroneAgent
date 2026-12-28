//! The sealed fleet join: what a drone and its ground station say to each other
//! on a hotspot everybody can listen to (see [`ados_protocol::fleet_join`]).
//!
//! The drone makes an X25519 key for one message and agrees a secret with the
//! ground station's public key, which it knows from the join file. Both
//! directions are encrypted under keys derived from that secret:
//!
//! ```text
//! key = session_key(x25519(eph, station), label ‖ eph_pub ‖ gs_key ‖ challenge)
//! ```
//!
//! with the label [`REQUEST`] or [`ANSWER`], the two public keys as raw bytes
//! and the challenge as the text it was given in. The cipher is
//! ChaCha20Poly1305 with a random nonce and no associated data.
//!
//! Deriving the secret takes one of the two secret keys, so a listener reads
//! neither direction, and an answer that opens was made by the station whose key
//! the drone was given. The challenge in the derivation ties a join to the one
//! moment the station asked for it.

use std::io;
use std::path::Path;

use ados_protocol::fleet_join::{
    public_key, JoinReply, JoinRequest, SealedAnswer, SealedJoin, JOIN_FILE_VERSION,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use x25519_dalek::StaticSecret;

use crate::sealed::{
    generate_keypair, open_under, random_nonce, seal_under, session_key, shared_secret, KeyPair,
    SealError,
};

/// The label of the drone's message. The number is the join file's version.
pub const REQUEST: &[u8] = b"ados-fleet-join/1 request\0";

/// The label of the ground station's message.
pub const ANSWER: &[u8] = b"ados-fleet-join/1 answer\0";

/// The label of [`relay_proof`].
const RELAY: &[u8] = b"ados-fleet-join/1 relay\0";

/// The keys of one exchange.
fn keys(
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    gs_key: &[u8; 32],
    challenge: &str,
) -> ([u8; 32], AnswerKey) {
    let key = |label: &[u8]| {
        let context = [label, eph_pub, gs_key, challenge.as_bytes()].concat();
        session_key(shared, &context)
    };
    (key(REQUEST), AnswerKey(key(ANSWER)))
}

/// Opens or seals the one answer to one join.
pub struct AnswerKey([u8; 32]);

impl AnswerKey {
    pub fn seal(&self, reply: &JoinReply) -> SealedAnswer {
        let nonce = random_nonce();
        let body = serde_json::to_vec(reply).expect("a join reply is plain data");
        SealedAnswer {
            nonce: hex::encode(nonce),
            sealed: BASE64.encode(seal_under(self.0, nonce, &body)),
        }
    }

    /// The reply in `answer`, when the ground station this join was sealed to
    /// made it.
    pub fn open(&self, answer: &SealedAnswer) -> Result<JoinReply, SealError> {
        let body = open_text(self.0, &answer.nonce, &answer.sealed)?;
        serde_json::from_slice(&body).map_err(|_| SealError::OpenFailed)
    }
}

fn open_text(key: [u8; 32], nonce: &str, sealed: &str) -> Result<Vec<u8>, SealError> {
    let nonce = hex::decode(nonce).map_err(|_| SealError::OpenFailed)?;
    let sealed = BASE64.decode(sealed).map_err(|_| SealError::OpenFailed)?;
    open_under(key, &nonce, &sealed)
}

/// Seal `request` to the ground station whose public key is `gs_key`, under the
/// `challenge` it gave.
pub fn seal_request(
    gs_key: &[u8; 32],
    challenge: &str,
    request: &JoinRequest,
) -> Result<(SealedJoin, AnswerKey), SealError> {
    let eph = generate_keypair();
    let shared = shared_secret(&eph.secret, gs_key)?;
    let (key, answer) = keys(&shared, &eph.public, gs_key, challenge);
    let nonce = random_nonce();
    let body = serde_json::to_vec(request).expect("a join request is plain data");
    let message = SealedJoin {
        v: JOIN_FILE_VERSION,
        eph_pub: hex::encode(eph.public),
        nonce: hex::encode(nonce),
        sealed: BASE64.encode(seal_under(key, nonce, &body)),
    };
    Ok((message, answer))
}

/// Proof of the relay secret a ground station gave this drone over the radio,
/// without the secret itself: the station asked may be another one.
pub fn relay_proof(relay_secret: &str, gs_key: &[u8; 32], challenge: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(relay_secret.as_bytes())
        .expect("HMAC accepts any key length");
    for part in [RELAY, gs_key, challenge.as_bytes()] {
        mac.update(part);
    }
    hex::encode(mac.finalize().into_bytes())
}

/// A ground station's own key pair.
pub struct StationKey(KeyPair);

impl StationKey {
    /// The key in the file at `path`; `None` when there is none.
    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let secret = public_key(text.trim())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a station key"))?;
        let secret = StaticSecret::from(secret);
        let public = x25519_dalek::PublicKey::from(&secret).to_bytes();
        Ok(Some(Self(KeyPair { secret, public })))
    }

    /// The key in the file at `path`, made now when there is none. A damaged
    /// file is replaced: drones that joined under the old key need a new join
    /// file, which is better than a station no drone can ever join again.
    pub fn load_or_create(path: &Path) -> io::Result<Self> {
        match Self::load(path) {
            Ok(Some(key)) => return Ok(key),
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                tracing::error!(path = %path.display(), "fleet_station_key_damaged_replaced");
            }
            Err(e) => return Err(e),
        }
        let pair = generate_keypair();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = hex::encode(pair.secret.to_bytes());
        ados_protocol::sidecar::write_atomic(path, body.as_bytes(), 0o600)?;
        Ok(Self(pair))
    }

    pub fn public(&self) -> &[u8; 32] {
        &self.0.public
    }

    /// Open a join sealed to this station under `challenge`.
    pub fn open(
        &self,
        message: &SealedJoin,
        challenge: &str,
    ) -> Result<(JoinRequest, AnswerKey), SealError> {
        let eph_pub = public_key(&message.eph_pub).ok_or(SealError::BadPublicKey)?;
        let shared = shared_secret(&self.0.secret, &eph_pub)?;
        let (key, answer) = keys(&shared, &eph_pub, self.public(), challenge);
        let body = open_text(key, &message.nonce, &message.sealed)?;
        let request = serde_json::from_slice(&body).map_err(|_| SealError::OpenFailed)?;
        Ok((request, answer))
    }
}

#[cfg(test)]
mod tests {
    use ados_protocol::fleet_join::{JoinAnswer, JoinRadio};

    use super::*;

    const CHALLENGE: &str = "00112233445566778899aabbccddeeff";

    fn station(dir: &tempfile::TempDir, name: &str) -> StationKey {
        StationKey::load_or_create(&dir.path().join("secrets").join(name)).unwrap()
    }

    fn request() -> JoinRequest {
        JoinRequest {
            device_id: "drone-0001".into(),
            name: "north".into(),
            addr: std::net::Ipv4Addr::new(192, 168, 4, 21),
            api_key: "ados_key_of_drone_0001".into(),
            token: "ab".repeat(32),
            registered_key: Some("ados_key_from_before".into()),
            relay_proof: None,
        }
    }

    fn admitted() -> JoinReply {
        JoinReply::Admitted(JoinAnswer {
            slot: 3,
            bssid: None,
            radio: Some(JoinRadio::new(&[0x5a; 64], 7, None)),
        })
    }

    #[test]
    fn both_ends_read_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let gs = station(&dir, "a.key");
        let (message, drone) = seal_request(gs.public(), CHALLENGE, &request()).unwrap();
        let (opened, answer) = gs.open(&message, CHALLENGE).unwrap();
        assert_eq!(opened, request());
        assert_eq!(drone.open(&answer.seal(&admitted())), Ok(admitted()));
    }

    /// What everyone on the hotspot sees of a join and its answer.
    #[test]
    fn a_listener_sees_no_id_no_key_and_no_token() {
        let dir = tempfile::tempdir().unwrap();
        let gs = station(&dir, "a.key");
        let asked = request();
        let (message, _) = seal_request(gs.public(), CHALLENGE, &asked).unwrap();
        let (_, answer) = gs.open(&message, CHALLENGE).unwrap();
        let answer = answer.seal(&admitted());
        let radio_key = [0x5a; 64];
        let seen = [
            serde_json::to_vec(&message).unwrap(),
            BASE64.decode(&message.sealed).unwrap(),
            serde_json::to_vec(&answer).unwrap(),
            BASE64.decode(&answer.sealed).unwrap(),
        ]
        .concat();
        let radio_text = BASE64.encode(radio_key);
        for secret in [
            asked.device_id.as_bytes(),
            asked.api_key.as_bytes(),
            asked.registered_key.as_deref().unwrap().as_bytes(),
            asked.token.as_bytes(),
            &radio_key,
            radio_text.as_bytes(),
        ] {
            assert!(!seen.windows(secret.len()).any(|w| w == secret));
        }
    }

    #[test]
    fn only_the_named_station_opens_a_join_and_only_under_its_challenge() {
        let dir = tempfile::tempdir().unwrap();
        let (gs, other) = (station(&dir, "a.key"), station(&dir, "b.key"));
        let (message, _) = seal_request(gs.public(), CHALLENGE, &request()).unwrap();
        assert!(other.open(&message, CHALLENGE).is_err());
        assert!(gs.open(&message, &"0".repeat(32)).is_err(), "a replay");
        assert!(gs.open(&message, CHALLENGE).is_ok());
    }

    #[test]
    fn a_changed_or_invented_answer_does_not_open() {
        let dir = tempfile::tempdir().unwrap();
        let gs = station(&dir, "a.key");
        let (message, drone) = seal_request(gs.public(), CHALLENGE, &request()).unwrap();
        let (_, answer) = gs.open(&message, CHALLENGE).unwrap();
        let good = answer.seal(&admitted());

        let mut raw = BASE64.decode(&good.sealed).unwrap();
        raw[0] ^= 1;
        let tampered = SealedAnswer {
            sealed: BASE64.encode(raw),
            ..good.clone()
        };
        assert!(drone.open(&tampered).is_err());

        // A stranger who knows the drone's public key and pretends to be the
        // station agrees another secret.
        let eph_pub = public_key(&message.eph_pub).unwrap();
        let stranger = station(&dir, "b.key");
        let shared = shared_secret(&stranger.0.secret, &eph_pub).unwrap();
        let (_, forged) = keys(&shared, &eph_pub, gs.public(), CHALLENGE);
        assert!(drone.open(&forged.seal(&admitted())).is_err());

        // The request's own bytes are no answer either.
        let echoed = SealedAnswer {
            nonce: message.nonce,
            sealed: message.sealed,
        };
        assert!(drone.open(&echoed).is_err());
        assert_eq!(drone.open(&good), Ok(admitted()));
    }

    #[test]
    fn a_low_order_key_is_refused_by_both_ends() {
        let dir = tempfile::tempdir().unwrap();
        let gs = station(&dir, "a.key");
        assert!(seal_request(&[0; 32], CHALLENGE, &request()).is_err());
        let (mut message, _) = seal_request(gs.public(), CHALLENGE, &request()).unwrap();
        message.eph_pub = "00".repeat(32);
        assert!(gs.open(&message, CHALLENGE).is_err());
    }

    #[test]
    fn the_station_key_is_made_once_and_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets/a.key");
        assert!(StationKey::load(&path).unwrap().is_none());
        let made = *StationKey::load_or_create(&path).unwrap().public();
        let again = *StationKey::load_or_create(&path).unwrap().public();
        assert_eq!(made, again);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, "damaged").unwrap();
        assert!(StationKey::load(&path).is_err());
        assert_ne!(
            made,
            *StationKey::load_or_create(&path).unwrap().public(),
            "a station with a damaged key can invite drones again"
        );
    }

    #[test]
    fn a_relay_proof_is_good_for_one_station_and_one_challenge() {
        let proof = relay_proof("secret", &[1; 32], CHALLENGE);
        assert_ne!(proof, relay_proof("secret", &[2; 32], CHALLENGE));
        assert_ne!(proof, relay_proof("secret", &[1; 32], "later"));
        assert_ne!(proof, relay_proof("other", &[1; 32], CHALLENGE));
    }

    /// Fixed inputs and the message they make, for a drone written in another
    /// language to check itself against.
    #[test]
    fn a_pinned_message_opens() {
        let secret = StaticSecret::from([0x22; 32]);
        let public = x25519_dalek::PublicKey::from(&secret).to_bytes();
        let gs = StationKey(KeyPair { secret, public });
        let message: SealedJoin = serde_json::from_str(PINNED).unwrap();
        assert_eq!(gs.open(&message, CHALLENGE).unwrap().0, request());
    }

    const PINNED: &str = r#"{"v": 1, "eph_pub": "7b0d47d93427f8311160781c7c733fd89f88970aef490d8aa0ee19a4cb8a1b14", "nonce": "3416c64d3f4917e13769c1c1", "sealed": "2rPDU7bhhlD9ER1WnO6tSjVSSvK6bRy+qTJiq4ZrL4SDXK1dGvY7LIOjECVRwv32a9YZVVNxbrcT3IoFOM9GhuB0K2/102CH6LPJ7tJ3zhr72rUuBmCH8tHS6HwRNZEoXUwPLrpc8SudV84Qt3VPxPzcEseG0JF4TUm4UhgRzwf8HjbmDtY5UEI67m1YsAOprfuY1ocbDCdOCcRvf4xG9Xyx/gy3tVqjIJ4ovz9CdXyH2AJQYIokqvDwMIKfjDXvAAKB9kwZ2EL1swJzXhzxM+P0CWMCPhBihO6kqhHrPQjaSbCkNH+QBmVNPxlfksuQ"}"#;
}
