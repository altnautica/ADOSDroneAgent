//! The `ados-gnss` process: receiver sources, PPS reader, command socket and
//! the 1 Hz sidecar.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use ados_protocol::paths::run_path;
use ados_protocol::shutdown::Shutdown;
use ados_sensorbus::time::mono_ns;
use ados_sensorbus::{Kind, Origin, Publisher, SyncObs, SyncSource};

use crate::config::{GnssConfig, Source};
use crate::pps::{Edge, PpsSource};
use crate::service::{Service, Shared};
use crate::sources::{self, Ingest};
use crate::{cmdsock, status};

const TICK: Duration = Duration::from_secs(1);
const PPS_FETCH_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a PPS device that failed is left before it is opened again.
const PPS_RETRY: Duration = Duration::from_secs(1);

fn init_logging() {
    use ados_protocol::logd::layer::LogdLayer;
    use tracing_subscriber::prelude::*;
    use tracing_subscriber::EnvFilter;

    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());
    #[cfg(target_os = "linux")]
    {
        if let Ok(journald) = tracing_journald::layer() {
            let _ = tracing_subscriber::registry()
                .with(EnvFilter::new(&filter))
                .with(journald)
                .with(LogdLayer::new("ados-gnss"))
                .try_init();
            return;
        }
    }
    let _ = tracing_subscriber::registry()
        .with(EnvFilter::new(&filter))
        .with(tracing_subscriber::fmt::layer())
        .with(LogdLayer::new("ados-gnss"))
        .try_init();
}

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

/// The `ados-gnss` binary's entry point.
pub fn run() -> ExitCode {
    init_logging();
    let config = ados_protocol::paths::config_path();
    let cfg = GnssConfig::load_from(&config);
    if cfg.receivers.is_empty() {
        tracing::info!("gnss_no_receivers_configured");
        return ExitCode::SUCCESS;
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!(error = %e, "gnss_runtime_failed");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(serve(cfg));
    ExitCode::SUCCESS
}

async fn serve(cfg: GnssConfig) {
    let shutdown = Shutdown::new();
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            wait_for_signal().await;
            shutdown.trigger();
        });
    }
    let bus = ados_sensorbus::socket_path();
    let publisher = Publisher::spawn(bus.clone(), Origin::Gnss);
    let shared = Service::new(&cfg, mono_ns()).shared();
    tracing::info!(receivers = cfg.receivers.len(), "gnss_service_starting");

    for (idx, r) in cfg.receivers.iter().enumerate() {
        let ingest = Ingest::new(
            shared.clone(),
            idx,
            publisher.clone(),
            r.source != Source::Hub,
        );
        tokio::spawn(sources::run(
            ingest,
            r.source.clone(),
            bus.clone(),
            shutdown.clone(),
        ));
    }
    if let Some(dev) = &cfg.pps_device {
        start_pps(dev, &shared, &publisher, &cfg.receivers[0].id, &shutdown);
    }
    let peers = run_path("linked-peers");
    tokio::spawn(cmdsock::serve(
        shared.clone(),
        run_path("gnss-cmd"),
        peers.clone(),
        shutdown.clone(),
    ));
    sd_ready();

    let sidecar = run_path("gnss");
    let mut write_failing = false;
    let mut tick = tokio::time::interval(TICK);
    loop {
        tokio::select! {
            _ = shutdown.wait() => break,
            _ = tick.tick() => {}
        }
        let targets = status::linked_peer_count(&peers);
        let now = mono_ns();
        let body = {
            let mut svc = shared.lock();
            svc.tick(now);
            svc.status(now, targets)
        };
        match status::write(&sidecar, &body) {
            Err(e) if !write_failing => {
                tracing::warn!(error = %e, "gnss_sidecar_write_failed");
                write_failing = true;
            }
            Ok(()) => write_failing = false,
            _ => {}
        }
        sd_watchdog();
    }
    tracing::info!("gnss_service_stopping");
}

async fn wait_for_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[cfg(target_os = "linux")]
fn open_pps(dev: &Path) -> std::io::Result<Box<dyn PpsSource>> {
    Ok(Box::new(crate::pps::DevPps::open(dev)?))
}

#[cfg(not(target_os = "linux"))]
fn open_pps(_dev: &Path) -> std::io::Result<Box<dyn PpsSource>> {
    Err(std::io::Error::other("PPS needs Linux"))
}

fn start_pps(dev: &Path, shared: &Shared, publisher: &Publisher, id: &str, shutdown: &Shutdown) {
    let (dev, shared, publisher, id, shutdown) = (
        dev.to_path_buf(),
        shared.clone(),
        publisher.clone(),
        id.to_string(),
        shutdown.clone(),
    );
    let spawned = std::thread::Builder::new()
        .name("gnss-pps".into())
        .spawn(move || pps_loop(|| open_pps(&dev), &shared, &publisher, &id, &shutdown));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "gnss_pps_thread_failed");
    }
}

/// Hand every edge to `on_edge` until shutdown. A device that is not there yet,
/// or that stops answering, is opened again every `retry`: the pulse line can
/// come up after this service, and go away and return with a USB receiver.
fn read_pulses(
    mut open: impl FnMut() -> std::io::Result<Box<dyn PpsSource>>,
    retry: Duration,
    shutdown: &Shutdown,
    mut on_edge: impl FnMut(Edge),
) {
    let mut src: Option<Box<dyn PpsSource>> = None;
    let mut reported = false;
    while !shutdown.is_fired() {
        let result = match src.as_mut() {
            Some(s) => s.fetch(PPS_FETCH_TIMEOUT),
            None => open().map(|s| {
                src = Some(s);
                None
            }),
        };
        match result {
            Ok(Some(edge)) => {
                reported = false;
                on_edge(edge);
            }
            Ok(None) => {}
            Err(e) => {
                if !reported {
                    tracing::warn!(error = %e, "gnss_pps_unavailable");
                    reported = true;
                }
                src = None;
                std::thread::sleep(retry);
            }
        }
    }
}

/// Publish every pulse of the PPS device `open` yields until shutdown.
pub fn pps_loop(
    open: impl FnMut() -> std::io::Result<Box<dyn PpsSource>>,
    shared: &Shared,
    publisher: &Publisher,
    id: &str,
    shutdown: &Shutdown,
) {
    read_pulses(open, PPS_RETRY, shutdown, |edge| {
        publish_pulse(edge, shared, publisher, id)
    });
}

/// Pair one pulse with receiver time and publish it as a `sync` pair.
fn publish_pulse(edge: Edge, shared: &Shared, publisher: &Publisher, id: &str) {
    let host_ns = edge.host_ns();
    let Some(utc_ns) = shared.lock().pairer.on_pulse(host_ns) else {
        return;
    };
    let obs = SyncObs {
        source: SyncSource::GnssPps,
        host_ns,
        source_ns: utc_ns,
        rtt_ns: 0,
        sim_time: false,
    };
    publisher.msgpack(Kind::Sync, id, &obs);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Yields one edge, then fails like an unplugged device.
    struct OnePulse(Option<Edge>);

    impl PpsSource for OnePulse {
        fn fetch(&mut self, _: Duration) -> std::io::Result<Option<Edge>> {
            self.0
                .take()
                .map(Some)
                .ok_or_else(|| std::io::Error::other("device gone"))
        }
    }

    #[test]
    fn a_missing_or_lost_pps_device_is_opened_again() {
        let shutdown = Shutdown::new();
        let mut opens = 0;
        let mut pulses = 0;
        read_pulses(
            || {
                opens += 1;
                if opens == 1 {
                    return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
                }
                Ok(Box::new(OnePulse(Some(Edge {
                    realtime_ns: opens,
                    rt_minus_mono_ns: 0,
                }))))
            },
            Duration::ZERO,
            &shutdown,
            |_| {
                pulses += 1;
                if pulses == 2 {
                    shutdown.trigger();
                }
            },
        );
        assert_eq!(pulses, 2, "one pulse from each device that came up");
        assert_eq!(opens, 3);
    }
}
