//! Sealing a message to an X25519 public key: ECDH, a 2-step HMAC-SHA256 key
//! derivation and ChaCha20Poly1305. The mesh invite, the phone invite and the
//! fleet join are all built on it, each under a context of its own.
//!
//! The derivation is NOT RFC 5869 HKDF: it is `HMAC(salt=0x00*32, shared) ->
//! prk; HMAC(prk, context || 0x01)`, built here from `hmac` + `sha2`. The `hkdf`
//! crate is deliberately NOT used because RFC 5869 differs in the info/counter
//! framing and would not open invites sealed by nodes already in the field.

use chacha20poly1305::aead::Aead;
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

type HmacSha256 = Hmac<Sha256>;

/// Why a message could not be sealed or opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    /// The public key is not 32 bytes, or is a low-order point.
    BadPublicKey,
    /// Another key, another context or changed bytes.
    OpenFailed,
}

impl std::fmt::Display for SealError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BadPublicKey => "the public key cannot be used",
            Self::OpenFailed => "the sealed message does not open",
        })
    }
}

impl std::error::Error for SealError {}

/// Build an X25519 `PublicKey` from a 32-byte slice (raw encoding).
fn pubkey_from_bytes(bytes: &[u8]) -> Result<PublicKey, SealError> {
    let arr: [u8; 32] = bytes.try_into().map_err(|_| SealError::BadPublicKey)?;
    Ok(PublicKey::from(arr))
}

/// The X25519 shared secret of `secret` and the other end's public key. A
/// low-order key is refused: it would make the secret a known value.
pub(crate) fn shared_secret(secret: &StaticSecret, peer_pub: &[u8]) -> Result<[u8; 32], SealError> {
    let shared = secret.diffie_hellman(&pubkey_from_bytes(peer_pub)?);
    if !shared.was_contributory() {
        return Err(SealError::BadPublicKey);
    }
    Ok(shared.to_bytes())
}

/// Encrypt `plaintext` under a session key that is used for one message, or
/// with a nonce that never repeats.
pub(crate) fn seal_under(key: [u8; 32], nonce: [u8; 12], plaintext: &[u8]) -> Vec<u8> {
    ChaCha20Poly1305::new(&Key::from(key))
        .encrypt(&Nonce::from(nonce), plaintext)
        .expect("a message far below the cipher's length limit")
}

/// Decrypt what [`seal_under`] made.
pub(crate) fn open_under(
    key: [u8; 32],
    nonce: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, SealError> {
    let nonce = Nonce::try_from(nonce).map_err(|_| SealError::OpenFailed)?;
    ChaCha20Poly1305::new(&Key::from(key))
        .decrypt(&nonce, ciphertext)
        .map_err(|_| SealError::OpenFailed)
}

/// A fresh random nonce.
pub(crate) fn random_nonce() -> [u8; 12] {
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).expect("OS RNG for nonce");
    nonce
}

/// An X25519 keypair: the owned secret + its raw 32-byte public half.
pub struct KeyPair {
    pub secret: StaticSecret,
    pub public: [u8; 32],
}

/// Generate an X25519 keypair. The public half is the raw 32-byte encoding.
pub fn generate_keypair() -> KeyPair {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).expect("OS RNG for X25519 keygen");
    let secret = StaticSecret::from(seed);
    let public = PublicKey::from(&secret).to_bytes();
    KeyPair { secret, public }
}

/// Derive the 32-byte ChaCha20Poly1305 session key from the ECDH shared secret.
///
/// This is the CUSTOM 2-step construction, NOT RFC 5869:
///
/// 1. `prk = HMAC-SHA256(key = 0x00 * 32, msg = shared)`
/// 2. `okm = HMAC-SHA256(key = prk, msg = context || 0x01)`
pub fn session_key(shared: &[u8], context: &[u8]) -> [u8; 32] {
    // Step 1: extract with an all-zero 32-byte salt. `KeyInit` is the one key
    // constructor trait shared by the HMAC and the chacha cipher.
    let mut mac =
        <HmacSha256 as KeyInit>::new_from_slice(&[0u8; 32]).expect("HMAC accepts any key length");
    mac.update(shared);
    let prk = mac.finalize().into_bytes();

    // Step 2: expand with the context and a single 0x01 counter byte.
    let mut mac2 =
        <HmacSha256 as KeyInit>::new_from_slice(&prk).expect("HMAC accepts any key length");
    mac2.update(context);
    mac2.update(&[0x01]);
    mac2.finalize().into_bytes().into()
}

/// A payload sealed to a peer's X25519 public key under a fresh ephemeral key:
/// the peer recovers the session key from `eph_pub` and its own secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedToPeer {
    pub eph_pub: [u8; 32],
    pub nonce: [u8; 12],
    /// ChaCha20Poly1305 ciphertext with the 16-byte tag appended.
    pub ciphertext: Vec<u8>,
}

/// Seal `plaintext` to `peer_pub` with a fresh ephemeral key and nonce, using
/// ECDH + [`session_key`] + ChaCha20Poly1305 (empty AD), under the caller's
/// `context`.
pub fn seal_to_peer(
    peer_pub: &[u8],
    context: &[u8],
    plaintext: &[u8],
) -> Result<SealedToPeer, SealError> {
    let mut eph_seed = [0u8; 32];
    getrandom::fill(&mut eph_seed).expect("OS RNG for X25519 keygen");
    seal_to_peer_with(eph_seed, random_nonce(), peer_pub, context, plaintext)
}

/// [`seal_to_peer`] with a caller-supplied ephemeral secret and nonce. Only for
/// reproducible test vectors: reusing either in production breaks the AEAD.
pub fn seal_to_peer_with(
    eph_secret: [u8; 32],
    nonce: [u8; 12],
    peer_pub: &[u8],
    context: &[u8],
    plaintext: &[u8],
) -> Result<SealedToPeer, SealError> {
    let secret = StaticSecret::from(eph_secret);
    let key = session_key(&shared_secret(&secret, peer_pub)?, context);
    Ok(SealedToPeer {
        eph_pub: PublicKey::from(&secret).to_bytes(),
        nonce,
        ciphertext: seal_under(key, nonce, plaintext),
    })
}

/// Open a [`SealedToPeer`] payload with the recipient's 32-byte secret.
pub fn open_from_peer(
    secret: &[u8; 32],
    eph_pub: &[u8],
    nonce: &[u8],
    ciphertext: &[u8],
    context: &[u8],
) -> Result<Vec<u8>, SealError> {
    let shared = shared_secret(&StaticSecret::from(*secret), eph_pub)?;
    open_under(session_key(&shared, context), nonce, ciphertext)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The KDF is the exact 2-step construction, reconstructed independently.
    #[test]
    fn session_key_matches_custom_two_step_construction() {
        let shared = [0x11u8; 32];
        let key = session_key(&shared, b"some-context");

        // Recompute the 2-step construction independently here to lock the exact
        // wiring (salt = 0x00*32, then HMAC(prk, context || 0x01)).
        let mut m1 = <HmacSha256 as KeyInit>::new_from_slice(&[0u8; 32]).unwrap();
        m1.update(&shared);
        let prk = m1.finalize().into_bytes();
        let mut m2 = <HmacSha256 as KeyInit>::new_from_slice(&prk).unwrap();
        m2.update(b"some-context");
        m2.update(&[0x01]);
        let expected: [u8; 32] = m2.finalize().into_bytes().into();

        assert_eq!(key, expected);
        // Sanity: the key is deterministic for a fixed shared secret + context.
        assert_eq!(key, session_key(&shared, b"some-context"));
        // A different context yields a different key (the 0x01 counter + context
        // are bound in).
        assert_ne!(key, session_key(&shared, b"other-context"));
    }

    #[test]
    fn sealed_to_peer_opens_only_with_the_peer_secret_and_context() {
        let phone = generate_keypair();
        let sealed = seal_to_peer(&phone.public, b"ctx-a", b"payload").unwrap();
        let secret = phone.secret.to_bytes();
        let opened = open_from_peer(
            &secret,
            &sealed.eph_pub,
            &sealed.nonce,
            &sealed.ciphertext,
            b"ctx-a",
        )
        .unwrap();
        assert_eq!(opened, b"payload");
        assert!(matches!(
            open_from_peer(
                &secret,
                &sealed.eph_pub,
                &sealed.nonce,
                &sealed.ciphertext,
                b"ctx-b"
            ),
            Err(SealError::OpenFailed)
        ));
        let other = generate_keypair().secret.to_bytes();
        assert!(open_from_peer(
            &other,
            &sealed.eph_pub,
            &sealed.nonce,
            &sealed.ciphertext,
            b"ctx-a"
        )
        .is_err());
        // An all-zero (low-order) peer key is refused rather than sealed to.
        assert!(matches!(
            seal_to_peer(&[0u8; 32], b"ctx-a", b"p"),
            Err(SealError::BadPublicKey)
        ));
    }
}
