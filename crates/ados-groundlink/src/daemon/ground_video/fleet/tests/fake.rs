//! A stand-in for mediamtx's control API and one for the drones' own HTTP API.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use ados_fleet_link::{Arrival, Gate};
use ados_protocol::mediamtx_api::ApiKey;
use http_body_util::{BodyExt, Full};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Read one request: its head, and the body its head declares.
async fn read_request(conn: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(conn.read_u8().await.ok()?);
    }
    let head = String::from_utf8(head).ok()?;
    let mut body = vec![0; header(&head, "Content-Length").map_or(0, |n| n.parse().unwrap())];
    conn.read_exact(&mut body).await.ok()?;
    Some((head, body))
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

async fn answer(conn: &mut TcpStream, status: u16, body: &Value) {
    let reply = format!("HTTP/1.1 {status} X\r\nConnection: close\r\n\r\n{body}");
    let _ = conn.write_all(reply.as_bytes()).await;
}

#[derive(Default)]
struct Paths {
    key: String,
    configured: BTreeMap<String, Value>,
    ready: HashSet<String>,
    /// Every change asked for, as `<verb> <path>`.
    asked: Vec<String>,
    /// A path whose changes are never answered.
    hung: Option<String>,
    /// A path whose changes are refused.
    refused: Option<String>,
}

/// mediamtx's control API: its paths, and the rules by which it changes them.
#[derive(Clone)]
pub struct MediaServer {
    pub port: u16,
    paths: Arc<Mutex<Paths>>,
}

impl MediaServer {
    /// Start one that takes `key` and has the given `paths` in its own file.
    pub async fn start(key: &ApiKey, paths: &[&str]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            paths: Arc::default(),
        };
        server.restart(key, paths);
        let serving = server.clone();
        tokio::spawn(async move {
            while let Ok((conn, _)) = listener.accept().await {
                tokio::spawn(serving.clone().serve(conn));
            }
        });
        server
    }

    /// What a restart leaves: a new key and the paths of the file alone.
    pub fn restart(&self, key: &ApiKey, paths: &[&str]) {
        *self.paths.lock().unwrap() = Paths {
            key: key.authorization(),
            configured: paths
                .iter()
                .map(|name| (name.to_string(), json!({"source": "publisher"})))
                .collect(),
            ..Paths::default()
        };
    }

    pub fn names(&self) -> Vec<String> {
        let paths = self.paths.lock().unwrap();
        paths.configured.keys().cloned().collect()
    }

    pub fn config(&self, name: &str) -> Option<Value> {
        self.paths.lock().unwrap().configured.get(name).cloned()
    }

    /// The changes asked for since the last call.
    pub fn take_asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut self.paths.lock().unwrap().asked);
        asked.sort();
        asked
    }

    pub fn set_ready(&self, name: &str, ready: bool) {
        let mut paths = self.paths.lock().unwrap();
        if ready {
            paths.ready.insert(name.to_string());
        } else {
            paths.ready.remove(name);
        }
    }

    pub fn hang(&self, name: Option<&str>) {
        self.paths.lock().unwrap().hung = name.map(str::to_string);
    }

    pub fn refuse(&self, name: Option<&str>) {
        self.paths.lock().unwrap().refused = name.map(str::to_string);
    }

    async fn serve(self, mut conn: TcpStream) {
        let Some((head, body)) = read_request(&mut conn).await else {
            return;
        };
        match self.handle(&head, &body) {
            Some((status, body)) => answer(&mut conn, status, &body).await,
            None => std::future::pending().await,
        }
    }

    /// The answer to one request, `None` for one that never gets any.
    fn handle(&self, head: &str, body: &[u8]) -> Option<(u16, Value)> {
        let mut paths = self.paths.lock().unwrap();
        if header(head, "Authorization") != Some(&paths.key) {
            return Some((401, json!({"status": "error"})));
        }
        let mut line = head.split_whitespace();
        let (method, target) = (line.next()?, line.next()?);
        if (method, target) == ("GET", "/v3/paths/list?itemsPerPage=1000") {
            let item = |name: &String| json!({"name": name, "ready": paths.ready.contains(name)});
            let items: Vec<Value> = paths.configured.keys().map(item).collect();
            return Some((200, json!({ "items": items })));
        }
        let (verb, name) = target.strip_prefix("/v3/config/paths/")?.split_once('/')?;
        paths.asked.push(format!("{verb} {name}"));
        if paths.hung.as_deref() == Some(name) {
            return None;
        }
        let sent = || serde_json::from_slice::<Value>(body).unwrap();
        if paths.refused.as_deref() == Some(name) {
            // An error text may quote the configuration it refuses.
            return Some((400, json!({"error": sent()["source"]})));
        }
        let known = paths.configured.contains_key(name);
        let status = match (method, verb, known) {
            ("POST", "add", false) | ("PATCH", "patch", true) => {
                paths.configured.insert(name.to_string(), sent());
                200
            }
            ("DELETE", "delete", true) => {
                paths.configured.remove(name);
                200
            }
            ("POST", "add", true) => 400,
            (_, _, false) => 404,
            _ => 405,
        };
        Some((status, json!({})))
    }
}

/// What a drone does when it is asked for its streams.
#[derive(Clone, Copy)]
pub enum Behaviour {
    Dual(bool),
    Silent,
}

/// The drones' own HTTP API. They share one address here, so the key a request's
/// ticket is made with says which drone it is for.
#[derive(Clone)]
pub struct Drones {
    pub port: u16,
    by_key: Arc<Mutex<HashMap<String, Behaviour>>>,
    gate: Arc<Gate>,
}

impl Drones {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let drones = Self {
            port: listener.local_addr().unwrap().port(),
            by_key: Arc::default(),
            gate: Arc::default(),
        };
        let serving = drones.clone();
        tokio::spawn(async move {
            while let Ok((conn, _)) = listener.accept().await {
                tokio::spawn(serving.clone().serve(conn));
            }
        });
        drones
    }

    pub fn set(&self, api_key: &str, behaviour: Behaviour) {
        let mut by_key = self.by_key.lock().unwrap();
        by_key.insert(api_key.to_string(), behaviour);
    }

    async fn serve(self, mut conn: TcpStream) {
        let Some((head, _)) = read_request(&mut conn).await else {
            return;
        };
        assert!(
            head.starts_with("GET /api/video/tier HTTP/1.1\r\n"),
            "{head}"
        );
        let mut request = http::Request::get("/api/video/tier");
        for line in head.lines().skip(1) {
            if let Some((name, value)) = line.split_once(": ") {
                request = request.header(name, value);
            }
        }
        let request = request.body(Full::<bytes::Bytes>::default()).unwrap();
        let known = self.by_key.lock().unwrap().clone();
        for (key, behaviour) in known {
            let (admission, dual) = match self.gate.admit(Some(&key), request.clone()) {
                // Another drone's.
                Arrival::Unticketed(_) | Arrival::Refused(None) => continue,
                Arrival::Refused(Some(challenge)) => {
                    let challenge = challenge.to_str().unwrap();
                    let name = ados_fleet_link::CHALLENGE_HEADER;
                    let reply = format!(
                        "HTTP/1.1 401 X\r\nConnection: close\r\n{name}: {challenge}\r\n\r\n"
                    );
                    let _ = conn.write_all(reply.as_bytes()).await;
                    return;
                }
                Arrival::Admitted(_, admission) => match behaviour {
                    Behaviour::Dual(dual) => (admission, dual),
                    Behaviour::Silent => std::future::pending().await,
                },
            };
            let body = Full::new(bytes::Bytes::from(json!({"dual": dual}).to_string()));
            let reply = admission.prove(&self.gate, &http::Method::GET, http::Response::new(body));
            let mut head = String::from("HTTP/1.1 200 X\r\nConnection: close\r\n");
            for (name, value) in reply.headers() {
                let _ = write!(head, "{name}: {}\r\n", value.to_str().unwrap());
            }
            let body = reply.into_body().collect().await.unwrap().to_bytes();
            let _ = conn.write_all(format!("{head}\r\n").as_bytes()).await;
            let _ = conn.write_all(&body).await;
            return;
        }
        answer(&mut conn, 401, &json!({})).await;
    }
}

/// Collects the text of every log event on this thread.
#[derive(Clone, Default)]
pub struct LogText(Arc<Mutex<String>>);

/// Ends the collecting when dropped.
pub struct Collecting {
    _on_this_thread: tracing::subscriber::DefaultGuard,
    _second: tracing::Dispatch,
}

impl LogText {
    /// Collect from now on.
    pub fn start() -> (Self, Collecting) {
        let log = Self::default();
        // While a process has a single dispatcher, `tracing` asks only the
        // current thread's whether an event is wanted, and keeps the answer: a
        // test on another thread that logs an event first would turn it off
        // here. With two it asks both.
        let collecting = Collecting {
            _second: tracing::Dispatch::new(Self::default()),
            _on_this_thread: tracing::subscriber::set_default(log.clone()),
        };
        (log, collecting)
    }

    pub fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

impl tracing::field::Visit for LogText {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0.lock().unwrap(), "{field}={value:?} ");
    }
}

impl tracing::Subscriber for LogText {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}
