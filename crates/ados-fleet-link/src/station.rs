//! The ground station's side: the one client its services ask a drone on the
//! hotspot with.
//!
//! What a drone's clock says is taken from its last proven answer or challenge,
//! so an exchange costs one round trip, and two when the drone's service has
//! just started. Nothing a stranger at the drone's address answers is handed on.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use ados_protocol::nonce_cache::random_nonce_hex;
use bytes::Bytes;
use futures_util::FutureExt;
use http::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::client::legacy::{connect::HttpConnector, Client};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use parking_lot::Mutex;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::WebSocketStream;

use crate::gate::answer_head;
use crate::key::{LinkKey, MAC_LEN};
use crate::seal::{Opened, Sealed, Way};
use crate::socket::{Keys, Line, LinkStream};
use crate::{
    bodyless, Act, CHALLENGE_HEADER, HOP_HEADERS, LENGTH_HEADER, NONCE_HEADER, PROOF_HEADER,
    TICKET_HEADER,
};

/// A WebSocket to a drone, signed both ways.
pub type Socket = WebSocketStream<LinkStream<TcpStream>>;

/// How long a connection to a drone may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// An idle connection is closed after this long; a poll every second keeps its.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// How fresh the drone's clock has to be for a request that cannot be sent
/// twice.
const FRESH: Duration = Duration::from_secs(5);
/// A clock nobody asked for in this long is forgotten.
const FORGET: Duration = Duration::from_secs(600);
/// The epoch of a ticket sent before the drone's is known.
const NO_EPOCH: &str = "-";

/// One service of a drone: where it is, and the drone's pairing key.
#[derive(Clone)]
pub struct Peer {
    pub addr: SocketAddr,
    key: LinkKey,
    id: Id,
}

/// A service as a key of the maps: its address and its key's fingerprint.
type Id = (SocketAddr, [u8; MAC_LEN]);

impl Peer {
    pub fn new(addr: SocketAddr, api_key: &str) -> Self {
        let key = LinkKey::derive(api_key);
        let id = (addr, key.id());
        Self { addr, key, id }
    }
}

/// Why there is no answer from the drone.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("the drone cannot be reached: {0}")]
    Unreachable(String),
    #[error("whoever answers at the drone's address (status {0}) does not hold its key")]
    Stranger(u16),
    #[error("the drone did not take the request")]
    Refused,
    #[error("the drone does not sign its stream")]
    Unsigned,
    #[error("the drone's answer could not be read: {0}")]
    Body(String),
    #[error("the drone did not answer in time")]
    Timeout,
}

/// What a drone's clock said, and when that was heard.
struct Clock {
    epoch: String,
    said: Duration,
    at: Instant,
}

/// A drone's proven answer.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// A request that went out, for reading its answer.
pub struct Sent {
    nonce: String,
    method: Method,
    path: String,
}

/// How a WebSocket is opened.
#[derive(Clone, Copy)]
pub struct Dial<'a> {
    /// The path, with its query.
    pub path: &'a str,
    /// The largest message, and frame, taken from the drone.
    pub max_message: usize,
    /// The read buffer, allocated up front for every connection.
    pub read_buffer: usize,
    /// What to set on the socket before anything is sent.
    pub prepare: fn(&TcpStream) -> std::io::Result<()>,
    /// For all of it, the second attempt included.
    pub timeout: Duration,
}

/// The client. Cheap to share behind an `Arc`; one per process is enough.
pub struct Station {
    clocks: Mutex<HashMap<Id, Clock>>,
    /// Who answered without the key, so that it is logged once.
    strangers: Mutex<HashSet<Id>>,
    http: Client<HttpConnector, Sealed<Full<Bytes>>>,
}

impl Default for Station {
    fn default() -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
        connector.set_nodelay(true);
        Self {
            clocks: Mutex::default(),
            strangers: Mutex::default(),
            http: Client::builder(TokioExecutor::new())
                .pool_timer(TokioTimer::new())
                .pool_idle_timeout(IDLE_TIMEOUT)
                .build(connector),
        }
    }
}

impl Station {
    /// One request and its proven answer of at most `max_answer` bytes. The
    /// caller bounds the time. `json` is the body, if there is one.
    pub async fn call(
        &self,
        peer: &Peer,
        method: Method,
        path: &str,
        json: Option<Bytes>,
        max_answer: usize,
    ) -> Result<Answer, LinkError> {
        let attempt = || self.once(peer, &method, path, json.clone(), max_answer);
        match attempt().await {
            // Nothing was done, and the drone's clock is known now.
            Err(LinkError::Refused) => attempt().await,
            done => done,
        }
    }

    async fn once(
        &self,
        peer: &Peer,
        method: &Method,
        path: &str,
        json: Option<Bytes>,
        max_answer: usize,
    ) -> Result<Answer, LinkError> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", peer.addr))
            .body(())
            .map_err(|e| LinkError::Unreachable(e.to_string()))?;
        let headers = request.headers_mut();
        let length = json.as_ref().map(|j| j.len().to_string());
        let sent = self.stamp(peer, method, path, length.as_deref(), Act::Do, headers)?;
        let body = match json {
            Some(json) => {
                headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                Sealed::new(Full::new(json), &peer.key, Way::Up, &sent.nonce)
            }
            None => Sealed::plain(Full::default()),
        };
        let answer = self
            .http
            .request(request.map(|()| body))
            .await
            .map_err(|e| LinkError::Unreachable(e.to_string()))?;
        let (parts, body) = self.open(peer, &sent, None, answer)?.into_parts();
        let body = Limited::new(body, max_answer).collect().await;
        Ok(Answer {
            status: parts.status,
            headers: parts.headers,
            body: body.map_err(|e| LinkError::Body(e.to_string()))?.to_bytes(),
        })
    }

    /// Learn the drone's clock unless it was heard just now, before a request
    /// that cannot be sent a second time.
    pub async fn greet(&self, peer: &Peer) -> Result<(), LinkError> {
        let fresh = |c: &Clock| c.at.elapsed() < FRESH;
        if self.clocks.lock().get(&peer.id).is_some_and(fresh) {
            return Ok(());
        }
        self.clocks.lock().remove(&peer.id);
        match self.once(peer, &Method::GET, "/", None, 0).await {
            Err(LinkError::Refused) | Ok(_) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Put a ticket for `method` and `path` into `headers`. `length` is `None`
    /// for a request without a body, `?` for one of unknown length; a body has
    /// to go through [`Station::seal`].
    pub(crate) fn stamp(
        &self,
        peer: &Peer,
        method: &Method,
        path: &str,
        length: Option<&str>,
        act: Act,
        headers: &mut HeaderMap,
    ) -> Result<Sent, LinkError> {
        let nonce = random_nonce_hex()
            .ok_or_else(|| LinkError::Unreachable("this system has no randomness".into()))?;
        let (epoch, ms) = match self.clocks.lock().get(&peer.id) {
            Some(c) => (c.epoch.clone(), (c.said + c.at.elapsed()).as_millis()),
            None => (NO_EPOCH.to_owned(), 0),
        };
        let ms = ms.to_string();
        let mac = peer.key.mac(
            &[
                "request",
                &epoch,
                &ms,
                &nonce,
                act.word(),
                method.as_str(),
                path,
                length.unwrap_or_default(),
            ]
            .map(str::as_bytes),
        );
        let ticket = format!(
            "v1|{epoch}|{ms}|{nonce}|{}|{}",
            act.word(),
            hex::encode(mac)
        );
        let value = |text: &str| {
            HeaderValue::from_str(text).map_err(|e| LinkError::Unreachable(e.to_string()))
        };
        headers.insert(HeaderName::from_static(TICKET_HEADER), value(&ticket)?);
        if let Some(length) = length {
            headers.insert(HeaderName::from_static(LENGTH_HEADER), value(length)?);
        }
        Ok(Sent {
            nonce,
            method: method.clone(),
            path: path.to_owned(),
        })
    }

    /// `request`, whose URI is the path it goes to on the drone, with a ticket
    /// and its body sealed. [`Station::greet`] first: it cannot be sent again.
    pub fn seal<B>(
        &self,
        peer: &Peer,
        act: Act,
        request: Request<B>,
    ) -> Result<(Request<Sealed<B>>, Sent), LinkError>
    where
        B: http_body::Body,
    {
        let (mut parts, body) = request.into_parts();
        let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let length = match parts.headers.remove(CONTENT_LENGTH) {
            Some(length) => length.to_str().ok().map(str::to_owned),
            None => http_body::Body::size_hint(&body)
                .exact()
                .map(|n| n.to_string()),
        };
        let length = length.unwrap_or_else(|| "?".to_owned());
        let some = (length != "0").then_some(length.as_str());
        let sent = self.stamp(peer, &parts.method, path, some, act, &mut parts.headers)?;
        let body = match some {
            Some(_) => Sealed::new(body, &peer.key, Way::Up, &sent.nonce),
            None => Sealed::plain(body),
        };
        Ok((Request::from_parts(parts, body), sent))
    }

    /// The drone's answer to `sent`, once its proof holds. A header the drone
    /// does not vouch for is dropped. `line` is that of the connection a WebSocket
    /// was asked for on: nothing passes on it after a 101 until this returns.
    pub fn open<B>(
        &self,
        peer: &Peer,
        sent: &Sent,
        line: Option<&Line>,
        response: Response<B>,
    ) -> Result<Response<Opened<B>>, LinkError> {
        let (mut parts, body) = response.into_parts();
        self.open_head(peer, sent, parts.status, &mut parts.headers)?;
        if let (StatusCode::SWITCHING_PROTOCOLS, Some(line)) = (parts.status, line) {
            self.sign(peer, sent, line, &mut parts.headers)?;
        }
        let body = (!bodyless(&sent.method, parts.status)).then_some(body);
        let body = Opened::new(body, &peer.key, Way::Down, &sent.nonce);
        Ok(Response::from_parts(parts, body))
    }

    /// Give `line` the keys of the socket the drone just opened. `headers` are
    /// those of its proven 101.
    fn sign(
        &self,
        peer: &Peer,
        sent: &Sent,
        line: &Line,
        headers: &mut HeaderMap,
    ) -> Result<(), LinkError> {
        let nonce = headers.remove(NONCE_HEADER).ok_or(LinkError::Unsigned)?;
        let nonce = nonce.to_str().map_err(|_| LinkError::Unsigned)?;
        let key = |way| peer.key.socket(way, &sent.nonce, nonce, &sent.path);
        let keys = Keys {
            up: key("up"),
            down: key("down"),
        };
        line.arm_station(keys)
            .then_some(())
            .ok_or(LinkError::Unsigned)
    }

    fn open_head(
        &self,
        peer: &Peer,
        sent: &Sent,
        status: StatusCode,
        headers: &mut HeaderMap,
    ) -> Result<(), LinkError> {
        let Some(names) = self.proven(peer, sent, status, headers) else {
            if self.take_challenge(peer, headers) {
                return Err(LinkError::Refused);
            }
            if self.strangers.lock().insert(peer.id) {
                tracing::warn!(addr = %peer.addr, %status, "fleet_link_answer_not_from_the_drone");
            }
            return Err(LinkError::Stranger(status.as_u16()));
        };
        self.strangers.lock().remove(&peer.id);
        let foreign: Vec<HeaderName> = headers
            .keys()
            .filter(|n| !names.iter().any(|m| m == n.as_str()))
            .filter(|n| !HOP_HEADERS.contains(&n.as_str()))
            .cloned()
            .collect();
        for name in foreign {
            headers.remove(name);
        }
        if let Some(length) = headers.remove(LENGTH_HEADER) {
            headers.insert(CONTENT_LENGTH, length);
        }
        Ok(())
    }

    /// The headers the proof covers, `None` when it does not hold.
    fn proven(
        &self,
        peer: &Peer,
        sent: &Sent,
        status: StatusCode,
        headers: &HeaderMap,
    ) -> Option<Vec<String>> {
        let proof = headers.get(PROOF_HEADER)?.to_str().ok()?;
        let mut fields = proof.splitn(3, '|');
        let (ms, names, mac) = (fields.next()?, fields.next()?, fields.next()?);
        let said = Duration::from_millis(ms.parse().ok()?);
        let list: Vec<&str> = names.split(',').filter(|n| !n.is_empty()).collect();
        let text = answer_head(&sent.nonce, status, ms, &list, headers);
        if !peer.key.verify_hex(&[&text], mac) {
            return None;
        }
        if let Some(clock) = self.clocks.lock().get_mut(&peer.id) {
            clock.said = said;
            clock.at = Instant::now();
        }
        Some(list.into_iter().map(str::to_owned).collect())
    }

    /// Set the drone's clock by the challenge in `headers`; whether there was a
    /// genuine one.
    pub(crate) fn take_challenge(&self, peer: &Peer, headers: &HeaderMap) -> bool {
        let read = || {
            let text = headers.get(CHALLENGE_HEADER)?.to_str().ok()?;
            let mut fields = text.splitn(3, '|');
            let (epoch, ms, mac) = (fields.next()?, fields.next()?, fields.next()?);
            let signed = [b"challenge", epoch.as_bytes(), ms.as_bytes()];
            let said = Duration::from_millis(ms.parse().ok()?);
            peer.key.verify_hex(&signed, mac).then(|| Clock {
                epoch: epoch.to_owned(),
                said,
                at: Instant::now(),
            })
        };
        let Some(clock) = read() else {
            return false;
        };
        let mut clocks = self.clocks.lock();
        clocks.retain(|_, c| c.at.elapsed() < FORGET);
        clocks.insert(peer.id, clock);
        true
    }

    /// Take the drone's service to have run for `said`.
    #[cfg(test)]
    pub(crate) fn set_clock_for_test(&self, peer: &Peer, said: Duration) {
        if let Some(clock) = self.clocks.lock().get_mut(&peer.id) {
            clock.said = said;
        }
    }

    /// Open a WebSocket to the drone. Its 101 is proven, so whoever is on the
    /// other end at that moment holds the key.
    pub async fn dial(&self, peer: &Peer, dial: Dial<'_>) -> Result<Socket, LinkError> {
        let attempt = || self.dial_once(peer, dial).boxed();
        let twice = async {
            match attempt().await {
                Err(LinkError::Refused) => attempt().await,
                done => done,
            }
        };
        tokio::time::timeout(dial.timeout, twice)
            .await
            .unwrap_or(Err(LinkError::Timeout))
    }

    async fn dial_once(&self, peer: &Peer, dial: Dial<'_>) -> Result<Socket, LinkError> {
        let failed = |e: String| LinkError::Unreachable(e);
        let tcp = TcpStream::connect(peer.addr)
            .await
            .map_err(|e| failed(e.to_string()))?;
        (dial.prepare)(&tcp).map_err(|e| failed(e.to_string()))?;
        let mut request = format!("ws://{}{}", peer.addr, dial.path)
            .into_client_request()
            .map_err(|e| failed(e.to_string()))?;
        let headers = request.headers_mut();
        let sent = self.stamp(peer, &Method::GET, dial.path, None, Act::Do, headers)?;
        let config = WebSocketConfig::default()
            .read_buffer_size(dial.read_buffer)
            .write_buffer_size(0)
            .max_message_size(Some(dial.max_message))
            .max_frame_size(Some(dial.max_message));
        let (stream, line) = LinkStream::station(tcp);
        let opened =
            tokio_tungstenite::client_async_with_config(request, stream, Some(config)).await;
        let (stream, mut answer) = match opened {
            Ok((stream, answer)) => (Some(stream), answer),
            Err(WsError::Http(answer)) => (None, *answer),
            Err(e) => return Err(failed(e.to_string())),
        };
        let status = answer.status();
        self.open_head(peer, &sent, status, answer.headers_mut())?;
        // A proven refusal of the stream itself.
        let stream = stream.ok_or_else(|| failed(format!("the drone answered {status}")))?;
        self.sign(peer, &sent, &line, answer.headers_mut())?;
        Ok(stream)
    }
}
