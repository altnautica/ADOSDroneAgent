//! The drone's side: which requests are from its ground station, and the proof
//! on what it answers them.

use std::time::{Duration, Instant};

use ados_protocol::nonce_cache::{random_nonce_hex, NonceCache};
use http::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, TRANSFER_ENCODING};
use http::{Method, Request, Response, StatusCode};

use crate::key::LinkKey;
use crate::seal::{Opened, Sealed, Way};
use crate::socket::{Keys, Line};
use crate::{
    bodyless, Act, CHALLENGE_HEADER, HOP_HEADERS, LENGTH_HEADER, NONCE_HEADER, PROOF_HEADER,
    TICKET_HEADER,
};

/// How old a ticket may be when it arrives: long enough for a packet to be sent
/// again a few times.
const GOOD_FOR: Duration = Duration::from_secs(15);
/// How far ahead of this clock a ticket may be. The station works the moment out
/// from the last answer, so the two drift apart only between answers.
const AHEAD: Duration = Duration::from_secs(5);
/// Spent nonces remembered. Only a holder of the key can add one.
const SPENT: usize = 8192;

/// The longest ticket read.
const MAX_TICKET: usize = 256;

/// One service's door to its ground station. Every service has its own, with an
/// epoch and spent nonces of its own.
pub struct Gate {
    /// `None` when the system has no randomness: nothing is admitted then.
    epoch: Option<String>,
    started: Instant,
    /// What the clock said when it started. Not zero in tests only.
    from: Duration,
    spent: NonceCache,
}

impl Default for Gate {
    fn default() -> Self {
        Self::starting_at(Duration::ZERO)
    }
}

/// A request that showed the key, to be answered with a proof.
pub struct Admission {
    key: LinkKey,
    nonce: String,
    act: Act,
    path: String,
}

/// What came in.
pub enum Arrival<B> {
    /// Without a ticket, or on a drone without a key: not this gate's to judge.
    Unticketed(Request<B>),
    /// Refused, with the challenge to send along to a caller that has the key.
    Refused(Option<HeaderValue>),
    /// From the ground station; the body is checked as it is read.
    Admitted(Box<Request<Opened<B>>>, Admission),
}

impl Gate {
    pub(crate) fn starting_at(from: Duration) -> Self {
        Self {
            epoch: random_nonce_hex(),
            started: Instant::now(),
            from,
            spent: NonceCache::new(SPENT, (GOOD_FOR + AHEAD).as_secs() as i64 + 1),
        }
    }

    fn now(&self) -> Duration {
        self.from + self.started.elapsed()
    }

    #[cfg(test)]
    pub(crate) fn advance_for_test(&mut self, by: Duration) {
        self.from += by;
    }

    /// Judge a request to the drone whose pairing key is `api_key`.
    pub fn admit<B>(&self, api_key: Option<&str>, request: Request<B>) -> Arrival<B> {
        let (Some(api_key), true) = (api_key, request.headers().contains_key(TICKET_HEADER)) else {
            return Arrival::Unticketed(request);
        };
        let path = request.uri().path_and_query().map_or("/", |p| p.as_str());
        let admission = match self.check(api_key, request.method(), path, request.headers()) {
            Ok(admission) => admission,
            Err(challenge) => return Arrival::Refused(challenge),
        };
        let (mut parts, body) = request.into_parts();
        parts.headers.remove(TICKET_HEADER);
        parts.headers.remove(CONTENT_LENGTH);
        parts.headers.remove(TRANSFER_ENCODING);
        let length = parts.headers.remove(LENGTH_HEADER);
        let body = Opened::new(
            length.is_some().then_some(body),
            &admission.key,
            Way::Up,
            &admission.nonce,
        );
        if let Some(length) = length {
            let plain = match length.as_bytes() {
                b"?" => (TRANSFER_ENCODING, HeaderValue::from_static("chunked")),
                _ => (CONTENT_LENGTH, length),
            };
            parts.headers.insert(plain.0, plain.1);
        }
        Arrival::Admitted(Box::new(Request::from_parts(parts, body)), admission)
    }

    /// Judge the ticket in `headers` for `method` and `path` and spend it. The
    /// error is the challenge for a caller that has the key.
    pub fn check(
        &self,
        api_key: &str,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
    ) -> Result<Admission, Option<HeaderValue>> {
        let text = |name| {
            headers
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
        };
        let ticket = text(TICKET_HEADER)
            .filter(|t| t.len() <= MAX_TICKET)
            .ok_or(None)?;
        let fields: Vec<&str> = ticket.split('|').collect();
        let ["v1", epoch, ms, nonce, act, mac] = fields[..] else {
            return Err(None);
        };
        let act = match act {
            "do" => Act::Do,
            "show" => Act::Show,
            _ => return Err(None),
        };
        let key = LinkKey::derive(api_key);
        let signed = [
            "request",
            epoch,
            ms,
            nonce,
            act.word(),
            method.as_str(),
            path,
            text(LENGTH_HEADER).unwrap_or_default(),
        ]
        .map(str::as_bytes);
        if nonce.len() != 32 || !key.verify_hex(&signed, mac) {
            return Err(None);
        }
        let now = self.now();
        let of_now = self.epoch.as_deref() == Some(epoch)
            && ms.parse().map(Duration::from_millis).is_ok_and(|at| {
                now.saturating_sub(at) <= GOOD_FOR && at.saturating_sub(now) <= AHEAD
            });
        let seconds = now.as_secs() as i64;
        if !of_now || !self.spent.admit(nonce, seconds, seconds) {
            return Err(self.challenge(&key));
        }
        Ok(Admission {
            key,
            nonce: nonce.to_owned(),
            act,
            path: path.to_owned(),
        })
    }

    fn challenge(&self, key: &LinkKey) -> Option<HeaderValue> {
        let epoch = self.epoch.as_deref()?;
        let ms = self.now().as_millis().to_string();
        let mac = key.mac(&[b"challenge", epoch.as_bytes(), ms.as_bytes()]);
        HeaderValue::from_str(&format!("{epoch}|{ms}|{}", hex::encode(mac))).ok()
    }
}

impl Admission {
    pub fn act(&self) -> Act {
        self.act
    }

    /// Answer the opening of a WebSocket: put a nonce and the proof into the
    /// `headers` of the 101, and have `line` sign everything after it. `false`
    /// when that cannot be done; the socket must not be opened then.
    #[must_use]
    pub fn switch(&self, gate: &Gate, line: &Line, headers: &mut HeaderMap) -> bool {
        let Some(nonce) = random_nonce_hex() else {
            return false;
        };
        let Ok(value) = HeaderValue::from_str(&nonce) else {
            return false;
        };
        let key = |way| self.key.socket(way, &self.nonce, &nonce, &self.path);
        let keys = Keys {
            up: key("up"),
            down: key("down"),
        };
        if !line.arm_drone(keys) {
            return false;
        }
        // The HTTP server takes it off a 101, which has no body.
        headers.remove(CONTENT_LENGTH);
        headers.insert(HeaderName::from_static(NONCE_HEADER), value);
        self.sign_head(gate, StatusCode::SWITCHING_PROTOCOLS, headers);
        true
    }

    /// `response` to a `method` request as it goes to the ground station.
    pub fn prove<B: http_body::Body>(
        &self,
        gate: &Gate,
        method: &Method,
        response: Response<B>,
    ) -> Response<Sealed<B>> {
        let (mut parts, body) = response.into_parts();
        let empty = bodyless(method, parts.status);
        let length = parts.headers.remove(CONTENT_LENGTH).or_else(|| {
            let exact = http_body::Body::size_hint(&body).exact()?;
            (!empty).then(|| HeaderValue::from(exact))
        });
        if let Some(length) = length {
            parts
                .headers
                .insert(HeaderName::from_static(LENGTH_HEADER), length);
        }
        self.sign_head(gate, parts.status, &mut parts.headers);
        let body = match empty {
            true => Sealed::plain(body),
            false => Sealed::new(body, &self.key, Way::Down, &self.nonce),
        };
        Response::from_parts(parts, body)
    }

    /// Put the proof for `status` and `headers` into `headers`.
    fn sign_head(&self, gate: &Gate, status: StatusCode, headers: &mut HeaderMap) {
        headers.remove(PROOF_HEADER);
        let ms = gate.now().as_millis().to_string();
        let names: Vec<&str> = headers
            .keys()
            .map(HeaderName::as_str)
            .filter(|name| !HOP_HEADERS.contains(name))
            .collect();
        let mac = self
            .key
            .mac(&[&answer_head(&self.nonce, status, &ms, &names, headers)]);
        let proof = format!("{ms}|{}|{}", names.join(","), hex::encode(mac));
        if let Ok(proof) = HeaderValue::from_str(&proof) {
            headers.insert(HeaderName::from_static(PROOF_HEADER), proof);
        }
    }
}

/// The refusal of a ticket: a 401 with the challenge, if there is one to give.
pub fn refuse<B>(challenge: Option<HeaderValue>, body: B) -> Response<B> {
    let mut refusal = Response::new(body);
    *refusal.status_mut() = StatusCode::UNAUTHORIZED;
    if let Some(challenge) = challenge {
        let name = HeaderName::from_static(CHALLENGE_HEADER);
        refusal.headers_mut().insert(name, challenge);
    }
    refusal
}

/// The text an answer's proof is over.
pub(crate) fn answer_head(
    nonce: &str,
    status: StatusCode,
    ms: &str,
    names: &[&str],
    headers: &HeaderMap,
) -> Vec<u8> {
    let mut text = format!("answer\n{nonce}\n{}\n{ms}", status.as_str()).into_bytes();
    for name in names {
        for value in headers.get_all(*name) {
            text.push(b'\n');
            text.extend_from_slice(name.as_bytes());
            text.push(b':');
            text.extend_from_slice(value.as_bytes());
        }
    }
    text
}
