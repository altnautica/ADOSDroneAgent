//! `ados-pic` daemon.
//!
//! The sole owner of the PIC arbiter state. Serves the arbiter over the
//! Unix-domain control socket (the IPC seam other processes reach it through),
//! runs the session watchdog (auto-release after the heartbeat timeout), and
//! reads the front-panel GPIO buttons. Modelled on `ados-supervisor`'s main.
//!
//! The panel input reader runs only on a board whose sidecar binds buttons or a
//! rotary encoder it can map to GPIO lines (see [`crate::buttons::board`]);
//! otherwise it is skipped with a logged reason and the daemon stays up for the
//! PIC seam alone, which every ground station needs regardless of whether it
//! has physical buttons.

use std::sync::{Arc, RwLock};

use anyhow::Result;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::Mutex;

use crate::buttons::{self, default_button_mapping};
use crate::buttons_ipc;
use crate::paths::{buttons_sock, pic_sock, pic_state_json};
use crate::pic_ipc;
use ados_hmi::eventbus::ButtonEventBus;
use ados_hmi::pic::PicArbiter;
use ados_protocol::shutdown::Shutdown;

fn init_logging() {
    use ados_protocol::logd::layer::LogdLayer;
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::EnvFilter;

    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());

    // The logd layer ships records to the logging daemon's ingest socket
    // alongside the primary sink; it is best-effort and never blocks the service.
    #[cfg(target_os = "linux")]
    {
        if let Ok(journald) = tracing_journald::layer() {
            let _ = tracing_subscriber::registry()
                .with(EnvFilter::new(&filter))
                .with(journald)
                .with(LogdLayer::new("ados-pic"))
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::registry()
        .with(EnvFilter::new(&filter))
        .with(tracing_subscriber::fmt::layer())
        .with(LogdLayer::new("ados-pic"))
        .try_init();
}

/// systemd readiness. No-op off Linux.
#[cfg(target_os = "linux")]
fn sd_ready() {
    if let Err(e) = sd_notify::notify(&[sd_notify::NotifyState::Ready]) {
        tracing::debug!(error = %e, "sd_notify READY failed");
    }
}

#[cfg(not(target_os = "linux"))]
fn sd_ready() {}

#[cfg(target_os = "linux")]
fn sd_watchdog() {
    let _ = sd_notify::notify(&[sd_notify::NotifyState::Watchdog]);
}

#[cfg(not(target_os = "linux"))]
fn sd_watchdog() {}

/// The `ados-pic` binary's entry point.
pub fn run() -> std::process::ExitCode {
    super::exit_code(serve())
}

#[tokio::main]
async fn serve() -> Result<()> {
    init_logging();
    tracing::info!("ados-pic starting");

    let arbiter: pic_ipc::SharedArbiter = Arc::new(Mutex::new(PicArbiter::new()));

    // The button fanout: the GPIO reader publishes classified presses here, and
    // the display/OLED layer subscribes over the control socket
    // (`subscribe_buttons`). Front-panel presses reach a consumer rather than
    // only the journal.
    let button_bus = ButtonEventBus::new();

    // The PIC state sidecar (`/run/ados/pic-state.json`): the IPC server mirrors
    // the arbiter snapshot here after every state-changing op, and the watchdog
    // below rewrites it on every tick (idle included), so a reader (the native
    // status route, the crsf hybrid merge, the injector gates, the display
    // layer) sees the live holder without a socket round-trip and never ages
    // a healthy idle arbiter past the staleness window.
    let sidecar_path = Arc::new(pic_state_json());

    // The IPC seam: the FastAPI /pic/* routes + the kiosk reach the arbiter
    // here, and the display layer streams button presses here. Always served —
    // every ground station needs it.
    {
        let arbiter = arbiter.clone();
        let button_bus = button_bus.clone();
        let sidecar_path = sidecar_path.clone();
        tokio::spawn(async move {
            // Serves until the process exits.
            pic_ipc::serve(
                arbiter,
                button_bus,
                &pic_sock(),
                Some(sidecar_path),
                Shutdown::new(),
            )
            .await;
        });
    }

    // The dedicated button fanout: the same classified presses, streamed on their
    // own socket so the HDMI cockpit relay can subscribe without touching the PIC
    // arbiter seam. Shares the one button bus, so short/long/cancel + the config
    // mapping stay single-source in the reader/classifier below.
    // Front-panel buttons: skip-clean when the board has no GPIO chip. The live
    // mapping handle is shared with the SIGHUP task so a remap is seen by the
    // next release.
    let mapping = Arc::new(RwLock::new(load_button_mapping()));

    {
        // The injection classifier shares the same mapping handle as the GPIO
        // reader, so a synthetic press resolves the same action a real one would
        // and a SIGHUP remap reaches both. It stays inert unless the operator
        // sets ADOS_BUTTONS_ALLOW_INJECT=1 (the op checks the env itself).
        let board = ados_protocol::paths::board_json();
        let sidecar = board.as_path();
        let mut classifier = ados_hmi::press::PressClassifier::with_pins(
            mapping.clone(),
            buttons::board_pins_or_default(sidecar),
        );
        if let Some(sw) = buttons::board_encoder_switch(sidecar) {
            classifier = classifier.with_encoder_switch(sw);
        }
        let inject = Arc::new(std::sync::Mutex::new(classifier));
        let button_bus = button_bus.clone();
        tokio::spawn(async move {
            buttons_ipc::serve(button_bus, Some(inject), &buttons_sock(), Shutdown::new()).await;
        });
    }

    spawn_button_reader(mapping.clone(), button_bus.clone());

    sd_ready();
    tracing::info!(sock = %pic_sock().display(), "ados-pic ready");

    // Session watchdog: auto-release a stale PIC after the heartbeat timeout and
    // refresh the state sidecar on every tick.
    let mut tick = pic_ipc::watchdog_interval();

    // The systemd keep-alive: fed from this loop, so a stalled session watchdog
    // withholds it, and only while the control socket answers a state read,
    // which also proves the arbiter is not locked up.
    let mut keepalive = super::keepalive_interval();
    let control_sock = pic_sock();

    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sighup = signal(SignalKind::hangup())?;

    loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Some(client) = pic_ipc::watchdog_pass(&sidecar_path, &arbiter).await {
                    tracing::info!(client_id = %client, "pic auto-released on heartbeat timeout");
                }
            }
            _ = keepalive.tick() => {
                if super::socket_answers(&control_sock, br#"{"op":"get_state"}"#).await {
                    sd_watchdog();
                } else {
                    tracing::warn!(
                        sock = %control_sock.display(),
                        "pic control socket is not answering; withholding the watchdog"
                    );
                }
            }
            _ = sighup.recv() => {
                tracing::info!("SIGHUP: reloading button mapping");
                let merged = load_button_mapping();
                if let Ok(mut m) = mapping.write() {
                    *m = merged;
                }
            }
            _ = sigterm.recv() => {
                tracing::info!("received SIGTERM");
                break;
            }
            _ = sigint.recv() => {
                tracing::info!("received SIGINT");
                break;
            }
        }
    }

    tracing::info!("ados-pic stopped");
    // The button reader runs on a blocking thread that may be parked on a
    // synchronous GPIO read; returning from main would drop the runtime and wait
    // for that thread to finish, which never happens, so the unit would sit in
    // "deactivating" until the systemd stop-timeout SIGKILLs it. Exit the process
    // directly on the shutdown signal instead — there is no shutdown-only state to
    // flush (the sidecar is mirrored after each op, and the socket is removed on
    // the next start), so an immediate exit is clean.
    std::process::exit(0);
}

/// Load + merge `ground_station.ui.buttons.mapping` over the defaults of the
/// node's resolved profile (a visor gets the visor table). A missing config or
/// block falls back to the defaults verbatim. Re-resolved on every SIGHUP.
fn load_button_mapping() -> std::collections::HashMap<String, String> {
    let profile = ados_config::node_profile().replace('-', "_");
    match read_buttons_block() {
        Some(block) => buttons::merge_mapping(&profile, &block),
        None => default_button_mapping(&profile),
    }
}

/// Read the `ground_station.ui.buttons.mapping` node from the agent config, if
/// present. Best-effort: any read/parse error yields `None` and the caller uses
/// the defaults.
fn read_buttons_block() -> Option<serde_norway::Value> {
    let path = ados_protocol::paths::config_path();
    let text = std::fs::read_to_string(path).ok()?;
    let root: serde_norway::Value = serde_norway::from_str(&text).ok()?;
    root.get("ground_station")?
        .get("ui")?
        .get("buttons")?
        .get("mapping")
        .cloned()
}

/// How often the reader looks again for a board sidecar the supervisor has not
/// published yet.
#[cfg(target_os = "linux")]
const SIDECAR_RETRY: std::time::Duration = std::time::Duration::from_secs(3);

/// The board sidecar's text, read again every `every` until it is there: the
/// supervisor may publish it long after this daemon starts, and buttons must
/// work from then on. Blocks its thread. Logs the first miss only.
#[cfg(any(target_os = "linux", test))]
fn wait_for_sidecar(board: &std::path::Path, every: std::time::Duration) -> String {
    let mut logged = false;
    loop {
        match std::fs::read_to_string(board) {
            Ok(text) => return text,
            Err(e) => {
                if !logged {
                    logged = true;
                    tracing::info!(
                        sidecar = %board.display(),
                        error = %e,
                        "waiting for the board sidecar; no buttons until it is published"
                    );
                }
                std::thread::sleep(every);
            }
        }
    }
}

/// Spawn the panel input reader on a blocking task. It waits for the board
/// sidecar, resolves the board's button lines and its rotary encoder, and skips
/// each with a logged reason when the board binds none it can read; with
/// neither readable there is no reader. Only the chip-open is hardware-coupled;
/// presses classify through the shared [`PressClassifier`] and detents decode
/// through the encoder's quadrature decoder. Each event is published to
/// `button_bus` under its front-panel label (`B1`..`B4`, `ENC_CW`, `ENC_CCW`,
/// `ENC_SW`) so the display and the plugin subscribers act on it (and logged
/// for the journal).
#[cfg(target_os = "linux")]
fn spawn_button_reader(
    mapping: Arc<RwLock<std::collections::HashMap<String, String>>>,
    button_bus: ButtonEventBus,
) {
    use crate::buttons::{button_lines, encoder_lines, ButtonsSkip, EncoderSkip, BUTTON_PINS};
    use ados_hmi::eventbus::ButtonBusEvent;
    use ados_hmi::press::{ButtonEvent, PressClassifier};

    let board = ados_protocol::paths::board_json();
    tokio::task::spawn_blocking(move || {
        let text = wait_for_sidecar(&board, SIDECAR_RETRY);
        let lines = match button_lines(&text) {
            Ok(lines) => Some(lines),
            Err(skip) => {
                match &skip {
                    ButtonsSkip::NumberingUnknown { soc } => {
                        tracing::warn!(soc = %soc, "{}", skip.event())
                    }
                    ButtonsSkip::Reserved { gpio } => tracing::warn!(gpio, "{}", skip.event()),
                    _ => tracing::info!(sidecar = %board.display(), "{}", skip.event()),
                }
                None
            }
        };
        let encoder = match encoder_lines(&text) {
            Ok(encoder) => encoder,
            Err(skip) => {
                match &skip {
                    EncoderSkip::NumberingUnknown { soc } => {
                        tracing::warn!(soc = %soc, "{}", skip.event())
                    }
                    EncoderSkip::Reserved { gpio } | EncoderSkip::Conflict { gpio } => {
                        tracing::warn!(gpio, "{}", skip.event())
                    }
                    EncoderSkip::SidecarUnreadable => {
                        tracing::info!(sidecar = %board.display(), "{}", skip.event())
                    }
                }
                None
            }
        };
        if lines.is_none() && encoder.is_none() {
            return;
        }
        // Without readable buttons the reference pins only seed the labels; no
        // line is requested for them, so none of them ever reports a press.
        let pins = lines.map_or(BUTTON_PINS, |lines| lines.map(|l| l.gpio));
        let mut classifier = PressClassifier::with_pins(mapping, pins);
        if let Some(enc) = &encoder {
            classifier = classifier.with_encoder_switch(enc.sw.gpio);
        }
        let button_set: &[buttons::ButtonLine] = match &lines {
            Some(lines) => lines,
            None => &[],
        };
        tracing::info!(
            lines = ?button_set.iter().map(|l| (l.chip, l.line)).collect::<Vec<_>>(),
            gpio = ?button_set.iter().map(|l| l.gpio).collect::<Vec<_>>(),
            encoder = ?encoder.map(|e| e.lines().map(|l| l.gpio)),
            "button reader started"
        );
        let on_event = |label: String, ev: ButtonEvent| {
            tracing::info!(
                pin = ev.pin,
                label = %label,
                kind = ev.kind.as_str(),
                action = ?ev.action,
                "button event"
            );
            // Fan out to the display/OLED consumer and the plugin host.
            button_bus.publish(ButtonBusEvent {
                button: ev.pin,
                label,
                kind: ev.kind.as_str(),
                action: ev.action.clone(),
                timestamp_ms: ev.timestamp_ms,
            });
        };
        let result =
            buttons::run_event_loop(button_set, encoder.as_ref(), &mut classifier, on_event);
        if let Err(e) = result {
            // A read error here is not fatal to the PIC seam; log and let the
            // daemon stay up serving the socket.
            tracing::warn!(error = %e, "button reader exited");
        }
    });
}

/// Off Linux there is no character-device GPIO; the reader is a no-op so the
/// daemon still builds and serves the PIC seam on a dev host.
#[cfg(not(target_os = "linux"))]
fn spawn_button_reader(
    _mapping: Arc<RwLock<std::collections::HashMap<String, String>>>,
    _button_bus: ButtonEventBus,
) {
    tracing::debug!("button reader unavailable off Linux");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The supervisor publishes the board sidecar late: the reader is still
    /// waiting for it, however many looks that took.
    #[test]
    fn a_board_sidecar_published_late_is_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("board.json");
        let (tx, rx) = std::sync::mpsc::channel();
        let path = board.clone();
        std::thread::spawn(move || {
            let _ = tx.send(wait_for_sidecar(&path, std::time::Duration::from_millis(5)));
        });
        assert!(rx
            .recv_timeout(std::time::Duration::from_millis(100))
            .is_err());
        // Renamed into place, the way the supervisor publishes it.
        let staged = dir.path().join("board.json.tmp");
        std::fs::write(&staged, "{}").unwrap();
        std::fs::rename(&staged, &board).unwrap();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(),
            "{}"
        );
    }
}
