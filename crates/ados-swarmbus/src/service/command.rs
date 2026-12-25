//! The command socket: one newline-delimited JSON request per connection.
//!
//! - `{"cmd":"stop","floor":<s>}` latches the fleet stop.
//! - `{"cmd":"resume","floor":<s>}` releases it. No directive from before flies
//!   again.
//! - `{"cmd":"directive","floor":<s>,"directive":{...}}` sends the listed slots on
//!   a [`DirectiveRequest`].
//!
//! `floor` is UTC seconds, the least epoch the order may be issued under, so a node
//! that has heard nobody yet does not issue below the fleet. The caller supplies it
//! because nothing here reads a wall clock.
//!
//! The reply is `{"ok":true,"epoch":<n>,"on_air":<bool>}` or
//! `{"ok":false,"error":<code>,"message":<text>}`. `on_air` says whether this node
//! can broadcast the order at all. Whether an aircraft holds it is only ever read
//! from that aircraft's own beacon.
//!
//! A stop and a resume are taken whatever the state of the radio or the key: an
//! operator who stops a drone at its own side means it.

use super::*;

use ados_protocol::ipc::supervise::serve_supervised;
use ados_protocol::shutdown::Shutdown;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::orders::DirectiveRequest;

/// Largest request line accepted, bytes.
const MAX_LINE: u64 = 4096;

/// How long a client has to send its request line.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
enum Request {
    Stop {
        #[serde(default)]
        floor: u32,
    },
    Resume {
        #[serde(default)]
        floor: u32,
    },
    Directive {
        #[serde(default)]
        floor: u32,
        directive: DirectiveRequest,
    },
}

fn refused(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "error": code, "message": message.into()})
}

/// Carry out one request line. The flag is whether the orders changed.
pub(super) fn handle(table: &Mutex<NeighborTable>, line: &str, now: Instant) -> (Value, bool) {
    let request: Request = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => return (refused("invalid_directive", e.to_string()), false),
    };
    let mut table = table.lock();
    let epoch = match request {
        Request::Stop { floor } => table.latch(true, floor, now),
        Request::Resume { floor } => table.latch(false, floor, now),
        Request::Directive { floor, directive } => {
            let (directive, ttl) = match directive.check() {
                Ok(d) => d,
                Err(why) => return (refused("invalid_directive", why), false),
            };
            if !table.fleet_key_bound() {
                let why = "This node has no fleet key, so no aircraft would trust the order.";
                return (refused("fleet_key_unbound", why), false);
            }
            match table.direct(directive, ttl, floor, now) {
                Some(epoch) => epoch,
                None => {
                    let why = "The fleet is stopped. Resume the swarm first.";
                    return (refused("swarm_stop_latched", why), false);
                }
            }
        }
    };
    let on_air = table.fleet_key_bound() && table.radio_iface().is_some();
    tracing::info!(
        stopped = table.orders().stopped(),
        epoch,
        on_air,
        "swarm_orders_issued"
    );
    (json!({"ok": true, "epoch": epoch, "on_air": on_air}), true)
}

/// Serve the command socket at `path` for the life of the task.
pub(super) async fn command_loop(
    path: std::path::PathBuf,
    table: Arc<Mutex<NeighborTable>>,
    wakes: Arc<Wakes>,
    clock: InstantClock,
) {
    serve_supervised(
        "swarm-cmd",
        || ados_protocol::ipc::bind_command_socket(&path, 0o660),
        |stream| {
            tokio::spawn(answer(stream, table.clone(), wakes.clone(), clock.clone()));
        },
        Shutdown::new(),
    )
    .await;
}

/// Read one request line from `stream`, carry it out and write its reply.
async fn answer(
    stream: UnixStream,
    table: Arc<Mutex<NeighborTable>>,
    wakes: Arc<Wakes>,
    clock: InstantClock,
) {
    let (rd, mut wr) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(rd.take(MAX_LINE));
    let read = tokio::time::timeout(REQUEST_TIMEOUT, reader.read_line(&mut line)).await;
    if !matches!(read, Ok(Ok(n)) if n > 0) {
        return;
    }
    let (reply, changed) = handle(&table, line.trim(), clock.now());
    if changed {
        wakes.ordered.notify_one();
        wakes.changed.notify_one();
    }
    let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
    let _ = wr.shutdown().await;
}
