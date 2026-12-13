//! Cryptographic primitives of the wire format.
//!
//! * Session packets: NaCl `crypto_box` (X25519 + XSalsa20-Poly1305), output
//!   laid out as `mac | ciphertext`.
//! * Data fragments: ChaCha20-Poly1305 in its original form with a 64-bit
//!   nonce. Keystream block 0 supplies the one-time Poly1305 key, encryption
//!   starts at block 1, and the tag covers
//!   `ad | le64(ad.len) | ciphertext | le64(ciphertext.len)` with no padding.

use chacha20::cipher::{KeyIvInit, StreamCipher};
use chacha20::{ChaCha20Legacy, LegacyNonce};
use crypto_box::aead::generic_array::GenericArray;
use crypto_box::aead::AeadInPlace;
use crypto_box::{PublicKey, SalsaBox, SecretKey};
use poly1305::universal_hash::{KeyInit, UniversalHash};
use poly1305::{Block, Poly1305};

use crate::wire::AEAD_TAG_LEN;

/// Session key length.
pub const SESSION_KEY_LEN: usize = 32;
/// Session packet nonce length.
pub const BOX_NONCE_LEN: usize = 24;
/// Authenticator prepended by `crypto_box`.
pub const BOX_MAC_LEN: usize = 16;

/// Authentication failed or the input was too short to hold a tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("authentication failed")]
pub struct AuthError;

/// Precomputed `crypto_box` state for one (own secret, peer public) pair.
pub(crate) struct SessionBox(SalsaBox);

impl SessionBox {
    pub(crate) fn new(secret: &[u8; 32], peer_public: &[u8; 32]) -> Self {
        Self(SalsaBox::new(
            &PublicKey::from(*peer_public),
            &SecretKey::from(*secret),
        ))
    }

    /// Appends `mac | ciphertext` of `plaintext` to `out`.
    pub(crate) fn seal(&self, nonce: &[u8; BOX_NONCE_LEN], plaintext: &[u8], out: &mut Vec<u8>) {
        let start = out.len();
        out.resize(start + BOX_MAC_LEN, 0);
        out.extend_from_slice(plaintext);
        let tag = self
            .0
            .encrypt_in_place_detached(
                GenericArray::from_slice(nonce),
                b"",
                &mut out[start + BOX_MAC_LEN..],
            )
            .expect("crypto_box sealing with empty associated data cannot fail");
        out[start..start + BOX_MAC_LEN].copy_from_slice(&tag);
    }

    /// Opens `mac | ciphertext` into `out` (replacing its contents).
    pub(crate) fn open(
        &self,
        nonce: &[u8; BOX_NONCE_LEN],
        boxed: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), AuthError> {
        if boxed.len() < BOX_MAC_LEN {
            return Err(AuthError);
        }
        let (mac, ciphertext) = boxed.split_at(BOX_MAC_LEN);
        out.clear();
        out.extend_from_slice(ciphertext);
        self.0
            .decrypt_in_place_detached(
                GenericArray::from_slice(nonce),
                b"",
                out,
                GenericArray::from_slice(mac),
            )
            .map_err(|_| AuthError)
    }
}

/// Encrypts `buf` in place and returns the tag.
pub(crate) fn aead_seal(
    key: &[u8; SESSION_KEY_LEN],
    nonce: &[u8; 8],
    ad: &[u8],
    buf: &mut [u8],
) -> [u8; AEAD_TAG_LEN] {
    let (mut cipher, mut mac) = aead_init(key, nonce);
    mac.update_with_len(ad);
    cipher.apply_keystream(buf);
    mac.update_with_len(buf);
    mac.finish()
}

/// Verifies `ciphertext | tag` and writes the plaintext to `out` (replacing its
/// contents). `out` is left empty on failure.
pub(crate) fn aead_open(
    key: &[u8; SESSION_KEY_LEN],
    nonce: &[u8; 8],
    ad: &[u8],
    sealed: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), AuthError> {
    out.clear();
    let Some(ct_len) = sealed.len().checked_sub(AEAD_TAG_LEN) else {
        return Err(AuthError);
    };
    let (ciphertext, tag) = sealed.split_at(ct_len);
    let (mut cipher, mut mac) = aead_init(key, nonce);
    mac.update_with_len(ad);
    mac.update_with_len(ciphertext);
    let expected = mac.finish();
    let diff = expected
        .iter()
        .zip(tag)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(AuthError);
    }
    out.extend_from_slice(ciphertext);
    cipher.apply_keystream(out);
    Ok(())
}

fn aead_init(key: &[u8; SESSION_KEY_LEN], nonce: &[u8; 8]) -> (ChaCha20Legacy, Mac) {
    let mut cipher = ChaCha20Legacy::new(&(*key).into(), &LegacyNonce::from(*nonce));
    let mut block0 = [0u8; 64];
    cipher.apply_keystream(&mut block0);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&block0[..32]);
    (cipher, Mac::new(&otk))
}

/// Poly1305 over a byte stream fed in arbitrary pieces, finished with the
/// unpadded final-block rule.
struct Mac {
    poly: Poly1305,
    buf: [u8; 16],
    len: usize,
}

impl Mac {
    fn new(key: &[u8; 32]) -> Self {
        Self {
            poly: Poly1305::new(&(*key).into()),
            buf: [0; 16],
            len: 0,
        }
    }

    /// Feeds `data` followed by its length as a little-endian u64.
    fn update_with_len(&mut self, data: &[u8]) {
        self.update(data);
        self.update(&(data.len() as u64).to_le_bytes());
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.len > 0 {
            let take = (16 - self.len).min(data.len());
            self.buf[self.len..self.len + take].copy_from_slice(&data[..take]);
            self.len += take;
            data = &data[take..];
            if self.len < 16 {
                return;
            }
            self.poly.update(&[Block::from(self.buf)]);
            self.len = 0;
        }
        let (blocks, rest) = Block::slice_as_chunks(data);
        self.poly.update(blocks);
        self.buf[..rest.len()].copy_from_slice(rest);
        self.len = rest.len();
    }

    fn finish(self) -> [u8; 16] {
        self.poly.compute_unpadded(&self.buf[..self.len]).into()
    }
}

/// Keystream-based generator for session keys and nonces, seeded once from
/// the operating system.
pub(crate) struct KeyRng(ChaCha20Legacy);

impl KeyRng {
    pub(crate) fn from_os() -> Result<Self, getrandom::Error> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed)?;
        Ok(Self::from_seed(seed))
    }

    pub(crate) fn from_seed(seed: [u8; 32]) -> Self {
        Self(ChaCha20Legacy::new(&seed.into(), &LegacyNonce::default()))
    }

    pub(crate) fn fill(&mut self, buf: &mut [u8]) {
        buf.fill(0);
        self.0.apply_keystream(buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aead_round_trip_and_tamper_detection() {
        let key = [7u8; 32];
        let nonce = [1, 2, 3, 4, 5, 6, 7, 8];
        let ad = [0x01, 1, 2, 3, 4, 5, 6, 7, 8];
        for len in [0usize, 1, 15, 16, 17, 100] {
            let plain: Vec<u8> = (0..len as u8).collect();
            let mut buf = plain.clone();
            let tag = aead_seal(&key, &nonce, &ad, &mut buf);
            buf.extend_from_slice(&tag);
            let mut out = Vec::new();
            aead_open(&key, &nonce, &ad, &buf, &mut out).unwrap();
            assert_eq!(out, plain);
            let last = buf.len() - 1;
            buf[last] ^= 1;
            assert_eq!(aead_open(&key, &nonce, &ad, &buf, &mut out), Err(AuthError));
            assert!(out.is_empty());
        }
    }

    #[test]
    fn box_round_trip_between_peers() {
        let a = SecretKey::from([1u8; 32]);
        let b = SecretKey::from([2u8; 32]);
        let tx = SessionBox::new(&a.to_bytes(), b.public_key().as_bytes());
        let rx = SessionBox::new(&b.to_bytes(), a.public_key().as_bytes());
        let nonce = [9u8; BOX_NONCE_LEN];
        let mut boxed = Vec::new();
        tx.seal(&nonce, b"session", &mut boxed);
        assert_eq!(boxed.len(), BOX_MAC_LEN + 7);
        let mut out = Vec::new();
        rx.open(&nonce, &boxed, &mut out).unwrap();
        assert_eq!(out, b"session");
        boxed[0] ^= 1;
        assert_eq!(rx.open(&nonce, &boxed, &mut out), Err(AuthError));
    }
}
