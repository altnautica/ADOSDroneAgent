//! Helpers for the LAN edge: request keying, the canonical request target and
//! the unreadable-config refusal.

use std::fmt::Write as _;
use std::net::IpAddr;

use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

use crate::auth::PeerKey;
use crate::security_state::{CONFIG_UNREADABLE_CODE, CONFIG_UNREADABLE_MESSAGE};

/// The header cloudflared stamps with the real client address on a request it
/// tunnels in over loopback.
pub(super) const CF_CONNECTING_IP: &str = "cf-connecting-ip";

/// The key the TCP edge charges a request to, stamped on every request for the
/// rate limit and the PIN lockout. Keying only, never authorization: a
/// tunnelled caller arrives on loopback and is told apart by its forwarded
/// address, which nothing trusts for access.
#[derive(Clone, Copy, Debug)]
pub struct PeerKeyHint(pub PeerKey);

/// The keying address for a request: a loopback peer carrying a parseable
/// `cf-connecting-ip` is keyed on that address, so two tunnelled clients do not
/// share one budget; anyone else is keyed on the socket peer.
pub(super) fn keying_peer(peer_ip: Option<IpAddr>, headers: &HeaderMap) -> PeerKey {
    let forwarded = peer_ip
        .filter(|ip| ip.to_canonical().is_loopback())
        .and_then(|_| headers.get(CF_CONNECTING_IP))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<IpAddr>().ok());
    PeerKey::of(forwarded.or(peer_ip))
}

/// Methods that change state: everything but the safe reads and the preflight.
pub(super) fn is_mutating(method: &Method) -> bool {
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The `503` an off-box mutation gets while the config has never been readable.
pub(super) fn config_unreadable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(serde_json::json!({
            "error": CONFIG_UNREADABLE_CODE,
            "message": CONFIG_UNREADABLE_MESSAGE,
        })),
    )
        .into_response()
}

/// Bytes a path segment carries unescaped (RFC 3986 `pchar` plus `/`).
fn is_path_safe(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b)
}

/// `uri` with its path replaced by the canonical encoding of `decoded`, the
/// query kept as sent. `None` if the result is not a valid URI.
pub(super) fn canonical_uri(uri: &Uri, decoded: &str) -> Option<Uri> {
    let mut target = String::with_capacity(decoded.len() + 8);
    for b in decoded.bytes() {
        if is_path_safe(b) {
            target.push(char::from(b));
        } else {
            let _ = write!(target, "%{b:02X}");
        }
    }
    if let Some(q) = uri.query() {
        target.push('?');
        target.push_str(q);
    }
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse().ok()?);
    Uri::from_parts(parts).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decoded_path_is_re_encoded_canonically() {
        let uri: Uri = "/%61pi/status?x=1".parse().unwrap();
        let out = canonical_uri(&uri, "/api/status").unwrap();
        assert_eq!(out.path(), "/api/status");
        assert_eq!(out.query(), Some("x=1"));
        let spaced = canonical_uri(&"/a%20b".parse().unwrap(), "/a b").unwrap();
        assert_eq!(spaced.path(), "/a%20b");
    }

    #[test]
    fn only_a_loopback_peer_is_keyed_on_its_forwarded_address() {
        let mut h = HeaderMap::new();
        h.insert(CF_CONNECTING_IP, "203.0.113.7".parse().unwrap());
        let loopback = Some(IpAddr::from([127, 0, 0, 1]));
        assert_eq!(
            keying_peer(loopback, &h),
            PeerKey::of(Some(IpAddr::from([203, 0, 113, 7])))
        );
        let mut h2 = HeaderMap::new();
        h2.insert(CF_CONNECTING_IP, "203.0.113.8".parse().unwrap());
        assert_ne!(keying_peer(loopback, &h), keying_peer(loopback, &h2));
        // A LAN peer cannot pick its own bucket with the header.
        let lan = Some(IpAddr::from([192, 168, 1, 50]));
        assert_eq!(keying_peer(lan, &h), PeerKey::of(lan));
        // An unparseable value keys on the socket peer.
        let mut junk = HeaderMap::new();
        junk.insert(CF_CONNECTING_IP, "not-an-ip".parse().unwrap());
        assert_eq!(keying_peer(loopback, &junk), PeerKey::of(loopback));
    }
}
