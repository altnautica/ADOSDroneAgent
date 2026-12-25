//! The `ados-clock` process: bus broker, tap consumer, 1 Hz publisher.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use ados_clock::chrony::ChronySink;
use ados_protocol::paths::run_path;
use ados_sensorbus::{time::mono_ns, Kind, Origin, Publisher};
use ados_service::{logging, notify, signals::StopSignals};
use tokio::task::JoinHandle;

use crate::engine::{write_sidecar, Engine};

/// Cadence of the `clock` frame, the sidecars and the watchdog ping.
pub const TICK: Duration = Duration::from_secs(1);
/// The stream id of the `clock` frames.
pub const CLOCK_SRC: &str = "clock";
/// The socket chrony binds for the refclock the installer configures.
const CHRONY_SOCK: &str = "/run/chrony.ados.sock";

/// The `ados-clock` binary's entry point.
pub fn run() -> ExitCode {
    match run_async() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "ados-clock failed");
            ExitCode::FAILURE
        }
    }
}

/// Where the 1 Hz outputs go.
struct Outputs {
    publisher: Publisher,
    clock_json: PathBuf,
    sensors_json: PathBuf,
    /// The sidecar write in flight on the blocking pool (fsync can stall).
    writer: Option<JoinHandle<std::io::Result<()>>>,
    /// Whether the last sidecar write failed (logged once per transition).
    write_failing: bool,
}

impl Outputs {
    async fn publish(&mut self, engine: &Engine, now: u64) {
        self.publisher
            .proto(Kind::Clock, CLOCK_SRC, &engine.clock.sample(now));
        if let Some(writer) = self.writer.take() {
            if !writer.is_finished() {
                // The previous write is still syncing; skip this second.
                tracing::debug!("clock sidecar write still in flight");
                self.writer = Some(writer);
                return;
            }
            let result = writer
                .await
                .unwrap_or_else(|e| Err(std::io::Error::other(e)));
            self.note(result);
        }
        let (clock, sensors) = (engine.clock.report(now), engine.streams.report(now));
        let (clock_json, sensors_json) = (self.clock_json.clone(), self.sensors_json.clone());
        self.writer = Some(tokio::task::spawn_blocking(move || {
            write_sidecar(&clock_json, &clock)?;
            write_sidecar(&sensors_json, &sensors)
        }));
    }

    fn note(&mut self, result: std::io::Result<()>) {
        match result {
            Err(e) if !self.write_failing => {
                tracing::warn!(error = %e, "clock sidecar write failed");
                self.write_failing = true;
            }
            Ok(()) if self.write_failing => {
                tracing::info!("clock sidecar writes recovered");
                self.write_failing = false;
            }
            _ => {}
        }
    }
}

#[tokio::main]
async fn run_async() -> anyhow::Result<()> {
    logging::init("ados-clock");
    let socket = ados_sensorbus::socket_path();
    let config = ados_protocol::paths::config_path();
    let sim_floor = crate::config::sim_floor(&config);
    tracing::info!(?sim_floor, "clock_sim_latency_floor");
    // On a node following the simulator's clock: the relay plugins follow
    // (`ADOS_CLOCK_FEED`), fed by the simulator on `clock_feed` + 2. Under
    // `clock_mode: lockstep` the relay is also the barrier: the pilot, the
    // router's control lanes and opted-in plugins register on the
    // participants socket, and each grant is acknowledged once all are done.
    // Each relay socket re-binds on its own, so the relay never dies with one.
    let gate = ados_config::simulation::read_gate(&config);
    if let Some(listen) = ados_time::plugin_feed(&gate) {
        let run_dir = ados_protocol::paths::run_dir();
        let socket = ados_time::relay_socket(&run_dir);
        let participants = ados_time::lockstep_socket(&gate, &run_dir);
        tokio::spawn(ados_time::relay(listen, socket, participants));
    }
    let (mut tap, stats) = crate::spawn_bus(&socket)?;
    let mut engine = Engine::new(Some(ChronySink::new(CHRONY_SOCK)), sim_floor);
    let mut out = Outputs {
        publisher: Publisher::spawn(socket.clone(), Origin::Host),
        clock_json: run_path("clock"),
        sensors_json: run_path("sensors"),
        writer: None,
        write_failing: false,
    };
    let mut stop = StopSignals::new()?;
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    notify::ready();
    tracing::info!(socket = %socket.display(), "clock_ready");
    loop {
        tokio::select! {
            signal = stop.recv() => { tracing::info!(signal, "stop signal received"); break; }
            Some(frame) = tap.recv() => engine.ingest(&frame, mono_ns()),
            _ = tick.tick() => {
                let now = mono_ns();
                engine.clock.track(now);
                out.publish(&engine, now).await;
                notify::watchdog();
            }
        }
    }
    let frames = stats.frames_in.load(std::sync::atomic::Ordering::Relaxed);
    tracing::info!(
        frames,
        chrony_samples = engine.chrony_sent(),
        "clock stopping"
    );
    remove_socket(&socket);
    Ok(())
}

fn remove_socket(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(error = %e, path = %path.display(), "bus socket remove failed");
        }
    }
}
