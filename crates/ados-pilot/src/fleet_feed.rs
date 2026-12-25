//! The swarm bus's socket: the neighbour table, one JSON line each time it
//! changes, with the least distance the swarm keeps between aircraft. Read in
//! a task of its own and handed on newest only, whatever the router's swarm
//! layer does: the pilot keeps clear of the fleet with that layer off.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ados_protocol::ipc::read_newline_line;
use ados_protocol::local_socket::UnixStream;
use ados_swarm::config::SeparationConfig;
use ados_swarm::{SwarmControlConfig, SwarmTable};
use tokio::io::BufReader;
use tokio::sync::watch;

/// Longest line accepted: several times a full fleet's table.
const MAX_LINE: usize = 64 * 1024;

/// One published table.
#[derive(Debug, Clone, PartialEq)]
pub struct FleetFrame {
    pub table: SwarmTable,
    /// `swarm.separation.hard_m`.
    pub hard_m: f32,
}

/// The swarm bus's socket.
pub fn socket_path() -> PathBuf {
    ados_protocol::paths::swarm_sock()
}

/// `swarm.separation.hard_m`, read again whenever the config file changes.
struct HardM {
    path: PathBuf,
    /// The file last read: when it was written, and its length.
    stamp: Option<(SystemTime, u64)>,
    hard_m: f32,
}

impl HardM {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            stamp: None,
            hard_m: hard_m(SeparationConfig::default()),
        }
    }

    fn current(&mut self) -> f32 {
        let stamp = stamp(&self.path);
        if stamp.is_some() && stamp != self.stamp {
            self.stamp = stamp;
            // A block that does not parse is reported by the loader; the
            // distance read before stands.
            if let Ok(s) = ados_config::schema::load_slice(&self.path, "/swarm/separation") {
                self.hard_m = hard_m(s);
            }
        }
        self.hard_m
    }
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// The distance as the swarm's own separation layer reads it.
fn hard_m(separation: SeparationConfig) -> f32 {
    let cfg = SwarmControlConfig {
        separation,
        ..SwarmControlConfig::default()
    };
    cfg.separation_tuning().hard_m as f32
}

/// Keep reading the socket forever. While it is down the last table stands:
/// the pilot ages it ([`SwarmTable::fixes`]).
pub async fn run(path: PathBuf, config: PathBuf, tx: watch::Sender<Option<FleetFrame>>) {
    let mut hard = HardM::new(config);
    while !tx.is_closed() {
        if let Err(e) = session(&path, &mut hard, &tx).await {
            tracing::debug!(error = %e, "pilot_fleet_feed_disconnected");
        }
        tokio::time::sleep(ados_protocol::retry::LOCAL_SOCKET.wait()).await;
    }
}

async fn session(
    path: &Path,
    hard: &mut HardM,
    tx: &watch::Sender<Option<FleetFrame>>,
) -> std::io::Result<()> {
    let mut rd = BufReader::new(UnixStream::connect(path).await?);
    tracing::info!("pilot_fleet_feed_connected");
    while let Some(line) = read_newline_line(&mut rd, MAX_LINE).await? {
        match serde_json::from_slice::<SwarmTable>(&line) {
            Ok(table) => {
                let hard_m = hard.current();
                if tx.send(Some(FleetFrame { table, hard_m })).is_err() {
                    return Ok(());
                }
            }
            Err(e) => tracing::warn!(error = %e, "pilot_fleet_table_unreadable"),
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn the_newest_table_arrives_with_the_configured_distance() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(
            &config,
            "swarm:\n  separation:\n    radius_m: 20\n    hard_m: 6\n",
        )
        .unwrap();
        let path = dir.path().join("swarm.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let (tx, mut rx) = watch::channel(None);
        let task = tokio::spawn(run(path, config, tx));
        let (mut conn, _) = listener.accept().await.unwrap();
        let table = SwarmTable {
            slot: Some(3),
            ..SwarmTable::default()
        };
        let line = serde_json::to_string(&table).unwrap();
        // A line that is no table is passed over.
        conn.write_all(format!("not a table\n{line}\n").as_bytes())
            .await
            .unwrap();
        rx.changed().await.unwrap();
        let got = rx.borrow_and_update().clone().unwrap();
        assert_eq!((got.table.slot, got.hard_m), (Some(3), 6.0));
        task.abort();
    }
}
