//! What the fleet's paths on the media server are configured with.

use std::net::Ipv4Addr;

use ados_link_model::config::FLEET_MAX_SLOTS;
use ados_link_model::encoder::GRID_PATH;
use ados_link_model::fleet_members::{grid_path, main_path, rtl_path};
use ados_protocol::rtsp_read::{RtspReadKey, RTSP_READ_USER};
use ados_video::mediamtx::{DEFAULT_RTSP_PORT, MAIN_PATH};
use serde_json::{json, Value};

/// How long a viewer waits for an on-demand stream to start. Under the ten
/// seconds the agent's `/whep` route waits for an answer, so the viewer is told
/// that the drone did not deliver rather than that the media server hangs.
const START_TIMEOUT: &str = "8s";

/// How long an on-demand stream keeps running after its last viewer left.
const CLOSE_AFTER: &str = "10s";

/// A stream a drone publishes, by its path on the drone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Main,
    /// The second encoder's. Only a drone that runs two has it.
    Grid,
}

impl Stream {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Main => MAIN_PATH,
            Self::Grid => GRID_PATH,
        }
    }
}

/// Where a path gets its video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// From the drone, over the hotspot.
    Drone(Pull),
    /// From the ingest on this box that hears the drone's radio.
    Radio,
    /// From another path of this server, by its name.
    Path(String),
}

impl Source {
    /// The path's configuration as the control API takes it. For a drone it
    /// holds its password.
    pub fn config(&self) -> Value {
        match self {
            Self::Drone(pull) => pull.config(),
            Self::Radio => json!({ "source": "publisher" }),
            Self::Path(name) => pull_config(
                format!("rtsp://{}:{DEFAULT_RTSP_PORT}/{name}", Ipv4Addr::LOCALHOST),
                false,
            ),
        }
    }
}

/// Names the source for the log, without a password.
impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Drone(pull) => write!(f, "{}/{}", pull.addr, pull.stream.as_str()),
            Self::Radio => f.write_str("radio"),
            Self::Path(name) => f.write_str(name),
        }
    }
}

fn pull_config(source: String, on_demand: bool) -> Value {
    json!({
        "source": source,
        "rtspTransport": "tcp",
        "sourceOnDemand": on_demand,
        "sourceOnDemandStartTimeout": START_TIMEOUT,
        "sourceOnDemandCloseAfter": CLOSE_AFTER,
    })
}

/// A drone's stream, pulled over the hotspot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    pub addr: Ipv4Addr,
    pub password: RtspReadKey,
    pub stream: Stream,
    /// Pulled only while somebody watches.
    pub on_demand: bool,
}

impl Pull {
    fn config(&self) -> Value {
        let source = format!(
            "rtsp://{RTSP_READ_USER}:{}@{}:{DEFAULT_RTSP_PORT}/{}",
            self.password.secret(),
            self.addr,
            self.stream.as_str()
        );
        pull_config(source, self.on_demand)
    }
}

/// Whether `name` is a path only this bridge makes: the station's own `main`, or
/// some slot's `dNN-grid`, `dNN-main` or `dNN-rtl`.
pub fn is_fleet_path(name: &str) -> bool {
    name == MAIN_PATH
        || slot_of(name).is_some_and(|slot| {
            [grid_path(slot), main_path(slot), rtl_path(slot)].contains(&name.to_string())
        })
}

/// The fleet slot `name` starts with the number of.
pub fn slot_of(name: &str) -> Option<u8> {
    let slot = name.strip_prefix('d')?.split_once('-')?.0.parse().ok()?;
    (1..=FLEET_MAX_SLOTS).contains(&slot).then_some(slot)
}

/// Whether `name` is the path of what some slot sends over the radio.
pub fn is_radio_path(name: &str) -> bool {
    slot_of(name).is_some_and(|slot| name == rtl_path(slot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_slots_own_paths_and_the_stations_belong_to_the_bridge() {
        for name in ["d01-grid", "d24-main", "d03-rtl", "main"] {
            assert!(is_fleet_path(name), "{name}");
        }
        for name in [
            "grid", "rtl", "d1-grid", "d00-main", "d25-rtl", "cam-main", "d01-low",
        ] {
            assert!(!is_fleet_path(name), "{name}");
        }
        assert!(is_radio_path("d03-rtl"));
        assert!(!is_radio_path("d03-grid") && !is_radio_path("main"));
    }

    #[test]
    fn the_password_reaches_the_server_and_never_the_log() {
        let source = Source::Drone(Pull {
            addr: Ipv4Addr::new(192, 168, 4, 21),
            password: RtspReadKey::derive("k"),
            stream: Stream::Grid,
            on_demand: false,
        });
        let secret = RtspReadKey::derive("k").secret().to_string();
        assert_eq!(
            source.config()["source"],
            format!("rtsp://viewer:{secret}@192.168.4.21:8554/grid")
        );
        assert!(!format!("{source:?} {source}").contains(&secret));
        assert_eq!(source.to_string(), "192.168.4.21/grid");
    }
}
