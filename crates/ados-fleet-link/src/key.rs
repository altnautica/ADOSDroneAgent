//! The keyed MAC both sides use.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

/// Keeps this use of the pairing key apart from every other.
const LABEL: &[u8] = b"ados-fleet-link-v1";

/// The bytes of one MAC.
pub(crate) const MAC_LEN: usize = 32;

/// A drone's pairing key, as this link uses it. Not `Debug`.
#[derive(Clone)]
pub(crate) struct LinkKey(Hmac<Sha256>);

impl LinkKey {
    pub(crate) fn derive(api_key: &str) -> Self {
        let keyed =
            |key: &[u8]| Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
        Self(keyed(&Self(keyed(api_key.as_bytes())).mac(&[LABEL])))
    }

    /// The key of one direction, `way`, of the socket opened on `path` in the
    /// handshake with these two nonces.
    pub(crate) fn socket(&self, way: &str, station: &str, drone: &str, path: &str) -> Self {
        let parts = ["socket", way, station, drone, path].map(str::as_bytes);
        let key = self.mac(&parts);
        Self(Hmac::new_from_slice(&key).expect("HMAC accepts any key length"))
    }

    /// `parts` joined with newlines, keyed.
    fn over(&self, parts: &[&[u8]]) -> Hmac<Sha256> {
        let mut mac = self.0.clone();
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                mac.update(b"\n");
            }
            mac.update(part);
        }
        mac
    }

    pub(crate) fn mac(&self, parts: &[&[u8]]) -> [u8; MAC_LEN] {
        self.over(parts).finalize().into_bytes().into()
    }

    /// Whether `mac` is the one over `parts`, in constant time.
    pub(crate) fn verify(&self, parts: &[&[u8]], mac: &[u8]) -> bool {
        self.over(parts).verify_slice(mac).is_ok()
    }

    pub(crate) fn verify_hex(&self, parts: &[&[u8]], mac: &str) -> bool {
        hex::decode(mac).is_ok_and(|mac| self.verify(parts, &mac))
    }

    /// Whether `start` begins the MAC over `parts`, in constant time.
    pub(crate) fn verify_start(&self, parts: &[&[u8]], start: &[u8]) -> bool {
        self.over(parts).verify_truncated_left(start).is_ok()
    }

    /// Tells this key from another one without giving it away.
    pub(crate) fn id(&self) -> [u8; MAC_LEN] {
        self.mac(&[b"id"])
    }
}
