//! Requests from the ground station whose hotspot this drone is on.
//!
//! They carry a ticket made with the pairing key instead of the key
//! ([`ados_fleet_link`]), and their answers a proof. A ticket has the rights of
//! the key and no more: the request goes on to [`super::tcp_edge`] as if it had
//! presented the key, so request signing still applies to it, and marked as
//! relayed, so the paths and config keys that change who the drone trusts stay
//! refused. A WebSocket opened with one is signed from its 101 on.

use super::*;

use ados_fleet_link::{refuse, Act, Arrival, Gate, Line};

/// What [`station_edge`] judges a ticket by.
#[derive(Clone)]
pub(super) struct StationEdge {
    pairing: Arc<PairingState>,
    gate: Arc<Gate>,
}

impl StationEdge {
    pub(super) fn new(pairing: Arc<PairingState>) -> Self {
        Self {
            pairing,
            gate: Arc::default(),
        }
    }
}

/// Take the ticket off a request, and prove the answer.
pub(super) async fn station_edge(
    State(edge): State<StationEdge>,
    request: Request,
    next: Next,
) -> Response {
    if !request
        .headers()
        .contains_key(ados_fleet_link::TICKET_HEADER)
    {
        return next.run(request).await;
    }
    let pairing = edge.pairing.current();
    let key = match &pairing {
        Pairing::Paired(key) => Some(key.as_str()),
        _ => None,
    };
    let (request, admission) = match edge.gate.admit(key, request) {
        Arrival::Unticketed(request) => return next.run(request).await,
        Arrival::Refused(challenge) => {
            let why = detail(
                StatusCode::UNAUTHORIZED,
                "The ground station's ticket is not valid here.",
            );
            let (parts, body) = why.into_parts();
            let mut refusal = refuse(challenge, body);
            refusal.headers_mut().extend(parts.headers);
            return refusal;
        }
        Arrival::Admitted(request, admission) => (request, admission),
    };
    let mut request = request.map(Body::new);
    let headers = request.headers_mut();
    headers.insert(auth::RELAYED_HEADER, http::HeaderValue::from_static("1"));
    if admission.act() == Act::Do {
        if let Some(Ok(mut key)) = key.map(http::HeaderValue::from_str) {
            key.set_sensitive(true);
            headers.insert("x-ados-key", key);
        }
    }
    let method = request.method().clone();
    let line = request.extensions().get::<Line>().cloned();
    let mut response = next.run(request).await;
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let signed =
            line.is_some_and(|line| admission.switch(&edge.gate, &line, response.headers_mut()));
        if signed {
            return response;
        }
        tracing::warn!("station_stream_not_signed_refused");
        response = detail(
            StatusCode::BAD_REQUEST,
            "A stream is opened on a connection of its own.",
        );
    }
    admission
        .prove(&edge.gate, &method, response)
        .map(Body::new)
}
