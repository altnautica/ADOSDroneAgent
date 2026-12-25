//! `WS /api/v1/setup/cloudflare/logs`: the tunnel's journal, one text frame per
//! line. Each client has its own `journalctl`, which ends with the socket.

use ados_config::side_effects::tunnel_unit_allowed;
use ados_control_core::probe::offload;
use ados_control_core::routes::ws::{
    caller_of, client_still_open, decide_ws_auth, keepalive_ticker, send_bounded, upgrade_with,
    ws_reject, PEER_SILENCE_LIMIT,
};
use ados_control_core::routes::ws_ticket::SCOPE_CLOUDFLARE_LOGS;
use ados_control_core::state::AppState;
use ados_proc::lines::BoundedLines;
use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use ados_protocol::pairing_posture::CallerClass;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::HeaderMap;
use axum::response::Response;
use tokio::time::Instant;

use crate::routes::setup::Config;

const DEFAULT_UNIT: &str = "cloudflared";

/// The log's tail sent first.
const BACKLOG: &str = "120";

/// The unit whose journal is followed: the configured one, when it is a
/// tunnel's.
fn log_unit(configured: &str) -> &str {
    let unit = configured.trim();
    if tunnel_unit_allowed(unit) {
        unit
    } else {
        DEFAULT_UNIT
    }
}

/// `WS /api/v1/setup/cloudflare/logs`.
pub async fn logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    caller: Option<Extension<CallerClass>>,
    ws: WebSocketUpgrade,
) -> Response {
    let auth = decide_ws_auth(&state, &headers, SCOPE_CLOUDFLARE_LOGS, caller_of(caller));
    let Some((ws, _)) = upgrade_with(ws, auth) else {
        return ws_reject();
    };
    let path = state.paths.config.clone();
    ws.on_upgrade(move |socket| async move {
        let unit = offload(move || {
            let config = Config::read(&path);
            log_unit(config.text("/remote_access/cloudflare/service_name")).to_string()
        })
        .await
        .unwrap_or_else(|| DEFAULT_UNIT.to_string());
        stream(socket, follow(&unit)).await;
    })
}

fn follow(unit: &str) -> std::io::Result<GroupChild> {
    let args = ["-u", unit, "-f", "-n", BACKLOG, "--no-pager", "-o", "short"].map(str::to_string);
    GroupChild::spawn(
        "tunnel-journal",
        Spec {
            program: "journalctl",
            args: &args,
            stdout: StdoutMode::Piped,
            stderr: StderrMode::Null,
        },
    )
}

/// A line as it may be shown. The tunnel does not log its token; a line that
/// looks like it holds one is withheld all the same.
fn shown(line: String) -> String {
    if line.contains("eyJ") && line.contains('.') {
        return "(token-shaped value redacted)".into();
    }
    line
}

/// Send the journal's lines until it or the client ends. A quiet tunnel logs
/// nothing for hours, so pings tell a client that left from one that waits.
async fn stream(mut socket: WebSocket, journal: std::io::Result<GroupChild>) {
    let mut journal = match journal {
        Ok(child) => child,
        Err(e) => {
            let text = format!("(journalctl could not be started: {e})");
            send_bounded(&mut socket, Message::Text(text.into())).await;
            return;
        }
    };
    let Some(lines) = journal.take_stdout() else {
        return;
    };
    let mut lines = BoundedLines::new(lines);
    let mut ticker = keepalive_ticker();
    let mut last_heard = Instant::now();
    loop {
        // `next_line` keeps a partial line when another branch wins.
        let more = tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line else {
                    let text = Message::Text("(journal stream ended)".into());
                    send_bounded(&mut socket, text).await;
                    return;
                };
                send_bounded(&mut socket, Message::Text(shown(line).into())).await
            }
            incoming = socket.recv() => {
                last_heard = Instant::now();
                client_still_open(&incoming)
            }
            _ = ticker.tick() => {
                last_heard.elapsed() <= PEER_SILENCE_LIMIT
                    && send_bounded(&mut socket, Message::Ping(Default::default())).await
            }
        };
        if !more {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_tunnel_unit_is_followed() {
        assert_eq!(log_unit("cloudflared-tunnel"), "cloudflared-tunnel");
        for other in ["ssh", "cloudflared; rm", "", "  "] {
            assert_eq!(log_unit(other), "cloudflared", "{other:?}");
        }
    }

    #[test]
    fn a_line_that_may_hold_a_token_is_withheld() {
        let plain = "Registered tunnel connection";
        assert_eq!(shown(plain.into()), plain);
        let secret = shown("token eyJhIjoi.x".into());
        assert_eq!(secret, "(token-shaped value redacted)");
    }
}
