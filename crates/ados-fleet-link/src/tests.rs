use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::key::LinkKey;
use crate::seal::{Opened, SealError, Sealed, Way};

const KEY: &str = "ados_the_pairing_key_of_the_drone";
const YEAR: Duration = Duration::from_secs(365 * 24 * 3600);

/// What the drone's service got: method, path and body.
type Got = Arc<Mutex<Vec<(Method, String, Bytes)>>>;

/// A drone's service behind `gate`, which answers with what it was sent.
async fn drone(gate: Arc<Gate>) -> (SocketAddr, Got) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let got = Got::default();
    let log = got.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (gate, log) = (gate.clone(), log.clone());
            let serve = service_fn(move |request| {
                let (gate, log) = (gate.clone(), log.clone());
                async move { Ok::<_, std::convert::Infallible>(serve(&gate, &log, request).await) }
            });
            let _ = tcp.set_nodelay(true);
            tokio::spawn(
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tcp), serve),
            );
        }
    });
    (at, got)
}

async fn serve(
    gate: &Gate,
    log: &Got,
    request: Request<hyper::body::Incoming>,
) -> Response<Sealed<Full<Bytes>>> {
    let (request, admission) = match gate.admit(Some(KEY), request) {
        Arrival::Unticketed(_) => return refuse(None, Sealed::plain(Full::default())),
        Arrival::Refused(challenge) => return refuse(challenge, Sealed::plain(Full::default())),
        Arrival::Admitted(request, admission) => (request, admission),
    };
    let (parts, body) = request.into_parts();
    let Ok(body) = body.collect().await else {
        let answer = Response::builder().status(400);
        return admission.prove(gate, &parts.method, answer.body(Full::default()).unwrap());
    };
    let body = body.to_bytes();
    log.lock()
        .push((parts.method.clone(), parts.uri.to_string(), body.clone()));
    let mut answer = Response::new(Full::new(body));
    let from = HeaderValue::from_static("the drone");
    answer.headers_mut().insert("x-from", from);
    admission.prove(gate, &parts.method, answer)
}

/// A wire between the station and `to`: what went over it, both ways.
async fn wire(to: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((station, _)) = listener.accept().await {
            let drone = TcpStream::connect(to).await.unwrap();
            let (sr, sw) = station.into_split();
            let (dr, dw) = drone.into_split();
            for (mut from, mut to) in [(sr, dw), (dr, sw)] {
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0; 16 * 1024];
                    while let Ok(n @ 1..) = from.read(&mut buf).await {
                        log.lock().extend_from_slice(&buf[..n]);
                        if to.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
    });
    (at, seen)
}

fn contains(all: &[u8], part: &str) -> bool {
    all.windows(part.len()).any(|w| w == part.as_bytes())
}

async fn ask(station: &Station, peer: &Peer, body: Option<&str>) -> Result<Answer, LinkError> {
    let method = body.map_or(Method::GET, |_| Method::POST);
    let body = body.map(|b| Bytes::from(b.to_owned()));
    station
        .call(peer, method, "/api/x?a=1", body, 1 << 20)
        .await
}

#[tokio::test]
async fn the_key_is_in_no_byte_sent_and_the_answer_is_the_drones() {
    let (at, got) = drone(Arc::default()).await;
    let (at, seen) = wire(at).await;
    let (station, peer) = (Station::default(), Peer::new(at, KEY));
    for body in [None, Some(r#"{"tier":"grid"}"#), None] {
        let answer = ask(&station, &peer, body).await.unwrap();
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.body, body.unwrap_or_default());
        assert_eq!(answer.headers["x-from"], "the drone");
    }
    assert_eq!(got.lock().len(), 3, "each was done once");
    assert_eq!(got.lock()[1].1, "/api/x?a=1");
    let seen = seen.lock();
    assert!(contains(&seen, TICKET_HEADER) && contains(&seen, "tier"));
    assert!(!contains(&seen, KEY));
    let derived = hex::encode(LinkKey::derive(KEY).id());
    assert!(!contains(&seen, &derived));
}

#[tokio::test]
async fn a_recorded_request_is_worth_nothing_again() {
    let gate = Arc::new(Gate::default());
    let (at, got) = drone(gate.clone()).await;
    let (wired, seen) = wire(at).await;
    let (station, peer) = (Station::default(), Peer::new(wired, KEY));
    ask(&station, &peer, None).await.unwrap();
    seen.lock().clear();
    ask(&station, &peer, None).await.unwrap();
    let request = {
        let seen = seen.lock();
        let end = seen.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        seen[..end].to_vec()
    };
    assert!(request.starts_with(b"GET "));
    // To the drone it was for, and to that drone after its service restarted.
    for at in [at, drone(Arc::default()).await.0] {
        let mut again = TcpStream::connect(at).await.unwrap();
        again.write_all(&request).await.unwrap();
        let mut answer = [0; 12];
        again.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"HTTP/1.1 401");
    }
    assert_eq!(got.lock().len(), 2);
}

#[tokio::test]
async fn whoever_else_answers_at_the_address_is_not_believed() {
    // One that knows the format and holds another drone's key, and one that
    // says yes to everything.
    let (other, got) = drone(Arc::default()).await;
    let station = Station::default();
    let refused = ask(&station, &Peer::new(other, "another key"), None).await;
    assert!(
        matches!(refused, Err(LinkError::Stranger(401))),
        "{refused:?}"
    );
    assert!(got.lock().is_empty());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = tcp.read(&mut [0; 4096]).await;
                let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 14\r\n\r\n{\"armed\":true}";
                let _ = tcp.write_all(answer).await;
            });
        }
    });
    let peer = Peer::new(at, KEY);
    let answer = ask(&station, &peer, None).await;
    assert!(
        matches!(answer, Err(LinkError::Stranger(200))),
        "{answer:?}"
    );
    assert!(station.greet(&peer).await.is_err());
    let dial = Dial {
        path: "/",
        max_message: 1024,
        read_buffer: 1024,
        prepare: |_| Ok(()),
        timeout: Duration::from_secs(5),
    };
    assert!(station.dial(&peer, dial).await.is_err());
}

#[tokio::test]
async fn a_clock_that_is_off_costs_one_more_round_and_nothing_else() {
    // The station believes the drone's service has run for a year; it has just
    // started. And the other way round.
    for (believed, actual) in [(YEAR, Duration::ZERO), (Duration::ZERO, YEAR)] {
        let gate = Arc::new(Gate::starting_at(actual));
        let (at, got) = drone(gate).await;
        let (station, peer) = (Station::default(), Peer::new(at, KEY));
        ask(&station, &peer, None).await.unwrap();
        station.set_clock_for_test(&peer, believed);
        ask(&station, &peer, Some("once")).await.unwrap();
        assert_eq!(got.lock().len(), 2, "the write was done once");
    }
}

fn signed(gate: &Gate, method: &str, path: &str, length: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let (station, at) = (Station::default(), "127.0.0.1:1".parse().unwrap());
    let peer = Peer::new(at, KEY);
    let method: Method = method.parse().unwrap();
    // The first ticket only gets the challenge.
    let stamp = |headers: &mut HeaderMap| {
        station
            .stamp(&peer, &method, path, length, Act::Do, headers)
            .unwrap()
    };
    stamp(&mut headers);
    let challenge = gate.check(KEY, &method, path, &headers).err().unwrap();
    let refusal = refuse(challenge, ());
    assert!(station.take_challenge(&peer, refusal.headers()));
    stamp(&mut headers);
    headers
}

#[test]
fn a_ticket_is_for_one_request_at_one_time() {
    let gate = Gate::default();
    let ok = |method: &str, path: &str, headers: &HeaderMap| {
        gate.check(KEY, &method.parse().unwrap(), path, headers)
            .is_ok()
    };
    let headers = signed(&gate, "GET", "/a?b", None);
    assert!(!ok("POST", "/a?b", &headers));
    assert!(!ok("GET", "/a", &headers));
    let mut with_body = headers.clone();
    with_body.insert(LENGTH_HEADER, HeaderValue::from_static("4"));
    assert!(!ok("GET", "/a?b", &with_body));
    assert!(ok("GET", "/a?b", &headers));
    assert!(!ok("GET", "/a?b", &headers), "spent");

    let late = |by| {
        let mut gate = Gate::default();
        let headers = signed(&gate, "GET", "/", None);
        gate.advance_for_test(by);
        gate.check(KEY, &Method::GET, "/", &headers)
    };
    assert!(late(Duration::from_secs(10)).is_ok());
    let refused = late(Duration::from_secs(16)).err().unwrap();
    assert!(refused.is_some(), "its holder is told the time");
    // A caller without the key learns nothing.
    let headers = signed(&gate, "GET", "/", None);
    let refused = gate.check("another", &Method::GET, "/", &headers);
    assert!(refused.err().unwrap().is_none());
}

type Body = Full<Bytes>;

async fn sealed(data: &[u8], nonce: &str) -> Vec<u8> {
    let body = Full::new(Bytes::copy_from_slice(data));
    let body = Sealed::new(body, &LinkKey::derive(KEY), Way::Down, nonce);
    body.collect().await.unwrap().to_bytes().to_vec()
}

async fn opened(wire: Vec<u8>, way: Way, nonce: &str) -> Result<Bytes, SealError> {
    let body: Opened<Body> = Opened::new(
        Some(Full::new(wire.into())),
        &LinkKey::derive(KEY),
        way,
        nonce,
    );
    Ok(body.collect().await?.to_bytes())
}

#[tokio::test]
async fn a_body_that_was_touched_is_not_handed_on() {
    let long = vec![7; seal::MAX_PIECE * 2 + 5];
    let wire = sealed(&long, "n1").await;
    assert_eq!(wire.len(), long.len() + 4 * 36);
    assert_eq!(opened(wire.clone(), Way::Down, "n1").await.unwrap(), long);
    let refused = |r: Result<Bytes, SealError>| r.unwrap_err().to_string();

    let mut touched = wire.clone();
    touched[seal::MAX_PIECE + 100] ^= 1;
    let piece = seal::MAX_PIECE + 36;
    let swapped = [&wire[piece..2 * piece], &wire[..piece], &wire[2 * piece..]].concat();
    let extra = [&wire[..], b"more"].concat();
    for wire in [touched, swapped, extra] {
        let why = refused(opened(wire, Way::Down, "n1").await);
        assert!(why.contains("not from"), "{why}");
    }
    // An answer given to another request, or sent back as a request's body.
    refused(opened(wire.clone(), Way::Down, "n2").await);
    refused(opened(wire.clone(), Way::Up, "n1").await);
    let cut = wire[..2 * piece].to_vec();
    assert!(refused(opened(cut, Way::Down, "n1").await).contains("cut short"));
}

/// Fixed values, for anything that speaks this in another language.
#[test]
fn known_answers() {
    let key = LinkKey::derive("k");
    let mac = |parts: &[&str]| {
        let parts: Vec<&[u8]> = parts.iter().map(|p| p.as_bytes()).collect();
        hex::encode(key.mac(&parts))
    };
    let nonce = "00112233445566778899aabbccddeeff";
    let request = ["request", "-", "0", nonce, "do", "GET", "/a", ""];
    assert_eq!(mac(&request), REQUEST);
    assert_eq!(mac(&["down", nonce, "0", "{}"]), PIECE);
    // The second message on a socket, from the drone.
    let other = "ffeeddccbbaa99887766554433221100";
    let socket = key.socket("down", nonce, other, "/a?b");
    let mac = socket.mac(&[&1u64.to_be_bytes(), b"hi"]);
    assert_eq!(hex::encode(mac), RECORD);
}

const REQUEST: &str = "7a508dd72ef7be75d42bc0d44d3c99e3e8f90669c527f82c2b94009916764091";
const PIECE: &str = "e150c0302c068b50e0bead347b99cb5a006c1b4ff450dd6f3d65346e41e40bf9";
const RECORD: &str = "524628e57121fe9fcccb82686c386a5034bfcbc3bb41df3eb493193c60983f66";

/// What the station's second of polling costs, of the network stack and of the
/// proofs.
#[tokio::test]
#[ignore = "a measurement"]
async fn cost_of_polling_24_drones() {
    let telemetry = "x".repeat(2000);
    let (station, mut peers) = (Station::default(), Vec::new());
    for _ in 0..24 {
        peers.push(Peer::new(drone(Arc::default()).await.0, KEY));
    }
    for peer in &peers {
        ask(&station, peer, None).await.unwrap();
    }
    let rounds = 200;
    let start = std::time::Instant::now();
    for _ in 0..rounds {
        for peer in &peers {
            ask(&station, peer, Some(&telemetry)).await.unwrap();
        }
    }
    println!(
        "24 calls, both ends and loopback: {:?}",
        start.elapsed() / rounds
    );

    let gate = Gate::default();
    let n = 4000;
    let peer = Peer::new("127.0.0.1:1".parse().unwrap(), KEY);
    let mut first = HeaderMap::new();
    let get = Method::GET;
    let stamp = |headers: &mut HeaderMap| {
        let path = "/api/telemetry";
        station
            .stamp(&peer, &get, path, None, Act::Do, headers)
            .unwrap()
    };
    stamp(&mut first);
    let challenge = gate
        .check(KEY, &get, "/api/telemetry", &first)
        .err()
        .unwrap();
    assert!(station.take_challenge(&peer, refuse(challenge, ()).headers()));
    let (mut at_drone, mut at_station) = (Duration::ZERO, Duration::ZERO);
    for _ in 0..n {
        let start = std::time::Instant::now();
        let mut request = Request::get("/api/telemetry")
            .body(Full::<Bytes>::default())
            .unwrap();
        let sent = stamp(request.headers_mut());
        at_station += start.elapsed();

        let start = std::time::Instant::now();
        let Arrival::Admitted(_, admission) = gate.admit(Some(KEY), request) else {
            panic!("refused");
        };
        let answer = Response::new(Full::new(Bytes::from(telemetry.clone())));
        let (parts, body) = admission.prove(&gate, &get, answer).into_parts();
        let body = Full::new(body.collect().await.unwrap().to_bytes());
        at_drone += start.elapsed();

        let start = std::time::Instant::now();
        let answer = station.open(&peer, &sent, None, Response::from_parts(parts, body));
        answer.unwrap().into_body().collect().await.unwrap();
        at_station += start.elapsed();
    }
    println!(
        "of it at the drone: {:?}, at the station: {:?}",
        at_drone / n,
        at_station / n
    );

    let big = vec![0u8; 64 << 20];
    let start = std::time::Instant::now();
    std::hint::black_box(sealed(&big, "n").await);
    println!("sealing 64 MiB: {:?}", start.elapsed());
}
