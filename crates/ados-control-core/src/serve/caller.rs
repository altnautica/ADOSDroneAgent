//! Who sent a request to the LAN edge: the `Host` check, the caller class and
//! the live browser-origin allow-list behind both CORS and that class.

use std::path::Path;
use std::sync::Arc;

use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, HeaderValue};
use tower_http::cors::AllowOrigin;

use ados_protocol::node_host::host_is_own;
use ados_protocol::pairing_posture::{classify_caller, Arrival, CallerClass, FORWARDED_HEADERS};
use ados_protocol::tailnet::own_tailnet;

use crate::config::{cloudflare_tunnel_enabled, default_cors_origins};
use crate::security_state::{SecurityState, SecurityView};

use super::{LocalAddr, PeerAddr};

/// The `421` body for a request addressed to a name that is not this node's.
pub(super) const WRONG_HOST_MESSAGE: &str =
    "This name does not belong to this device. Open it by its IP address, its .local name or its tailnet name.";

/// How a request arrived, from the addresses the accept loop stamped on it.
pub(super) fn arrival_of(extensions: &axum::http::Extensions) -> Arrival {
    let local = extensions.get::<LocalAddr>().map(|l| l.0);
    match extensions.get::<PeerAddr>() {
        Some(peer) => Arrival::new(peer.0, local),
        None => Arrival {
            local: local.map(|l| l.ip()),
            ..Arrival::default()
        },
    }
}

fn is_forwarded(headers: &HeaderMap) -> bool {
    FORWARDED_HEADERS.iter().any(|h| headers.contains_key(*h))
}

fn from_loopback(arrival: &Arrival) -> bool {
    arrival
        .peer
        .is_some_and(|ip| ip.to_canonical().is_loopback())
}

/// Whether the request addresses this node (see [`host_is_own`]).
///
/// The configured tunnel delivers its requests from loopback under its public
/// hostname, which this node does not know, so those pass while the tunnel is
/// on. The forwarding header alone is not enough: a page can set one, and the
/// public routes would then answer a rebound name.
pub(super) fn host_accepted(arrival: &Arrival, headers: &HeaderMap, config_path: &Path) -> bool {
    host_is_own(
        headers.get_all(HOST).iter().map(HeaderValue::as_bytes),
        arrival.local,
    ) || (from_loopback(arrival) && is_forwarded(headers) && cloudflare_tunnel_enabled(config_path))
}

/// The caller class of one request.
///
/// A page from another site open on this computer is remote, with one
/// exception: a page whose origin the operator allows (the hosted Mission
/// Control, or their own tailnet) is their browser on the local network. It may
/// claim an unpaired ground station on the same computer, and like any LAN
/// browser it needs the key or a PIN session for everything else.
pub(super) fn classify(
    arrival: &Arrival,
    headers: &HeaderMap,
    security: &SecurityState,
) -> CallerClass {
    let caller = classify_caller(
        arrival,
        |h| headers.get(h).map(HeaderValue::as_bytes),
        &own_tailnet().addrs,
    );
    let allowed_page = || {
        headers
            .get(ORIGIN)
            .is_some_and(|o| origin_allowed(security, o))
    };
    if caller == CallerClass::Remote
        && from_loopback(arrival)
        && !is_forwarded(headers)
        && allowed_page()
    {
        return CallerClass::OperatorLan;
    }
    caller
}

/// The CORS allow-list, see [`origin_allowed`].
pub(super) fn live_cors_origins(security: Arc<SecurityState>) -> AllowOrigin {
    AllowOrigin::predicate(move |origin: &HeaderValue, _parts| origin_allowed(&security, origin))
}

/// Whether the operator allows `origin` to call this node from a browser. Read
/// per request from the live security posture, so a
/// `security.api.cors_origins*` write applies without a restart. While the
/// config is unreadable only the default origins are allowed. A page served
/// over HTTPS from this node's own tailnet is allowed too: an operator may
/// serve Mission Control there. The Python half allows the same origins
/// (`is_own_tailnet_origin`).
fn origin_allowed(security: &SecurityState, origin: &HeaderValue) -> bool {
    let allowed = match security.current() {
        SecurityView::Known(cfg) => cfg.security.api.effective_cors_origins(),
        SecurityView::Unreadable => default_cors_origins(),
    };
    allowed.iter().any(|o| o.as_bytes() == origin.as_bytes())
        || origin
            .to_str()
            .is_ok_and(|origin| own_tailnet().owns_origin(origin))
}
