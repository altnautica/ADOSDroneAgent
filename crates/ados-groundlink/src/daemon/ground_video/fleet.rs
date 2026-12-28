//! Puts every fleet drone's video on the media server.
//!
//! Every drone in the slot registry has `dNN-rtl`, where the slot's
//! [`ingest`](super::ingest) publishes what comes over the radio. One that also
//! has a hotspot link gets two paths more:
//!
//! * `dNN-grid`, its always-on stream, pulled whether or not anybody watches.
//!   A drone with one encoder publishes only `main`, so its `dNN-grid` pulls
//!   that instead; the drone itself says which it is ([`probe`]). It is not
//!   pulled while the fleet table says that the radio carries the drone: a drone
//!   moved there to unload the hotspot must not go on loading it.
//! * `dNN-main`, its full-quality stream, pulled while somebody watches.
//!
//! The station's own picture is `main`, for its screens and for whoever asks
//! this station for video without naming a drone: the selected drone's, else the
//! lowest slot's ([`crate::selection::shown`]), from the path that carries it now.
//! It is pulled from this same server and is there only while that path has
//! video, so it says by itself whether the station has a picture.
//!
//! The paths are made over mediamtx's control API, so they last only as long as
//! the server's current configuration: a restarted mediamtx, and one that
//! reloaded its file after a pairing change, has none of them. The server's own
//! list is therefore read on every pass, and whatever is missing from it is
//! added again. The list hides passwords, so what a present path was last set
//! to is remembered here. Paths with any other name belong to somebody else and
//! are left alone.
//!
//! mediamtx retries a source it cannot reach every few seconds and reports each
//! failure. A drone that has been gone for [`Timing::away_after`] therefore
//! loses its `dNN-grid` until it answers again.

mod paths;
mod probe;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use ados_link_model::fleet_members::{grid_path, main_path, rtl_path, Bearer, FleetMembers};
use ados_link_model::pilot_target;
use ados_protocol::mediamtx_api::{self, ApiKey, ChangeError};
use ados_protocol::rtsp_read::RtspReadKey;
use ados_protocol::shutdown::Shutdown;
use ados_video::mediamtx::MAIN_PATH;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

use super::ingest::{DeliveredPackets, Ingests};
use crate::fleet::{FleetRegistry, FleetSlot, LanLink};
use paths::{is_fleet_path, Pull, Source, Stream};
use probe::Probe;

pub use paths::is_radio_path;

/// The port a drone's own agent answers HTTP on.
pub const DRONE_HTTP_PORT: u16 = 8080;

/// How often each part of the bridge looks again.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Between two passes over the registry and the server's paths.
    pub every: Duration,
    /// Before a drone that did not answer is asked again.
    pub ask_again: Duration,
    /// Before a drone that did answer is asked again.
    pub recheck: Duration,
    /// How long a drone neither answers nor streams before it counts as gone.
    pub away_after: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            every: Duration::from_secs(2),
            ask_again: Duration::from_secs(2),
            recheck: Duration::from_secs(10),
            away_after: Duration::from_secs(30),
        }
    }
}

/// Where the fleet, the media server and the drones are found.
#[derive(Debug, Clone)]
pub struct FleetVideo {
    /// The slot registry.
    pub registry: PathBuf,
    /// Where the operator's selection is kept.
    pub selection: PathBuf,
    /// Where the fleet table, which says what link each drone is on, is
    /// published.
    pub run_dir: PathBuf,
    /// Where the running mediamtx's control-API key is published.
    pub api_key: PathBuf,
    pub api_port: u16,
    pub drone_port: u16,
    pub timing: Timing,
}

impl FleetVideo {
    /// Keep the ingests and the media server's paths matching the registry until
    /// `shutdown`, counting what the radio delivers in `delivered`.
    pub async fn run(self, delivered: DeliveredPackets, shutdown: Shutdown) {
        let mut tick = tokio::time::interval(self.timing.every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut bridge = Bridge::new(self, Ingests::new(delivered));
        let passes = async {
            loop {
                tick.tick().await;
                bridge.pass().await;
            }
        };
        tokio::select! {
            () = passes => {}
            () = shutdown.wait() => {}
        }
    }
}

/// One drone the registry gives a hotspot link.
struct Drone {
    device_id: String,
    link: LanLink,
    /// The password of its RTSP server.
    password: RtspReadKey,
    /// Whether it runs two encoders, `None` until it has said so and again
    /// once it is gone.
    dual: Option<bool>,
    /// When it last answered or streamed, or its link last changed.
    alive_at: Instant,
    probe: Probe,
}

impl Drone {
    fn new(slot: &FleetSlot, link: &LanLink, video: &FleetVideo) -> Self {
        let peer = SocketAddr::from((link.addr, video.drone_port));
        Self {
            device_id: slot.device_id.clone(),
            password: RtspReadKey::derive(&link.api_key),
            dual: None,
            alive_at: Instant::now(),
            probe: Probe::start(slot.slot, peer, &link.api_key, video.timing),
            link: link.clone(),
        }
    }

    /// Take in what the drone last answered. `ready` says that its always-on
    /// stream is running, which proves it is there as well as an answer does.
    fn observe(&mut self, slot: u8, ready: bool, away_after: Duration) {
        let before = self.dual;
        if let Some(answer) = self.probe.latest() {
            self.dual = Some(answer.dual);
            self.alive_at = self.alive_at.max(answer.at);
        }
        if ready {
            self.alive_at = Instant::now();
        }
        if self.alive_at.elapsed() >= away_after {
            self.dual = None;
        }
        match self.dual {
            now if now == before => {}
            Some(dual) => tracing::info!(slot, dual, "fleet_video_drone_answered"),
            None => tracing::info!(slot, "fleet_video_drone_gone"),
        }
    }

    fn pull(&self, stream: Stream, on_demand: bool) -> Source {
        Source::Drone(Pull {
            addr: self.link.addr,
            password: self.password.clone(),
            stream,
            on_demand,
        })
    }
}

/// One change to a path of the media server.
enum Change {
    Add(Source),
    Patch(Source),
    Delete,
}

struct Bridge {
    video: FleetVideo,
    ingests: Ingests,
    /// Every registered slot.
    slots: BTreeSet<u8>,
    drones: BTreeMap<u8, Drone>,
    /// The drones the fleet table says the radio carries now.
    on_radio: HashSet<String>,
    /// The path of the picture the station shows.
    shown: Option<String>,
    /// What each path was last successfully set to.
    applied: HashMap<String, Source>,
    /// The paths whose last change failed, so a lasting failure is reported
    /// once.
    failing: HashSet<String>,
}

impl Bridge {
    fn new(video: FleetVideo, ingests: Ingests) -> Self {
        Self {
            video,
            ingests,
            slots: BTreeSet::new(),
            drones: BTreeMap::new(),
            on_radio: HashSet::new(),
            shown: None,
            applied: HashMap::new(),
            failing: HashSet::new(),
        }
    }

    /// Bring the media server's fleet paths in line with the registry. A server
    /// that is not running or does not answer is left for the next pass.
    async fn pass(&mut self) {
        let video = self.video.clone();
        let read = tokio::task::spawn_blocking(move || {
            let registry = FleetRegistry::load(&video.registry);
            let table = pilot_target::read_members(&video.run_dir, SystemTime::now());
            let shown = shown_path(&registry, table.as_ref(), &video.selection);
            (registry, table, shown, ApiKey::load(&video.api_key))
        });
        let Ok((registry, table, shown, key)) = read.await else {
            return;
        };
        self.follow(&registry);
        self.on_radio = table
            .iter()
            .flat_map(|doc| &doc.members)
            .filter(|m| m.bearer == Bearer::Rtl)
            .map(|m| m.device_id.clone())
            .collect();
        self.show(shown);
        let Some(key) = key else {
            return;
        };
        let Some(listed) = list(self.video.api_port, &key).await else {
            return;
        };
        let listed: HashMap<String, bool> = listed.into_iter().map(|p| (p.name, p.ready)).collect();
        let wanted = self.wanted(&listed);
        self.apply(&key, self.changes(&listed, wanted)).await;
    }

    /// Match the drones to the registry. A drone whose address or key changed
    /// keeps what it said about its streams, so its paths are changed in place.
    fn follow(&mut self, registry: &FleetRegistry) {
        self.slots = registry.slots().map(|s| s.slot).collect();
        self.ingests.follow(&self.slots);
        let mut before = std::mem::take(&mut self.drones);
        for slot in registry.slots() {
            let Some(link) = &slot.lan else {
                continue;
            };
            let known = before
                .remove(&slot.slot)
                .filter(|drone| drone.device_id == slot.device_id);
            let drone = match known {
                Some(drone) if drone.link == *link => drone,
                Some(drone) => Drone {
                    dual: drone.dual,
                    ..Drone::new(slot, link, &self.video)
                },
                None => Drone::new(slot, link, &self.video),
            };
            self.drones.insert(slot.slot, drone);
        }
    }

    /// Have the station show what `shown` says. While the fleet table does not
    /// say which link the drone is on, the picture stays where it was.
    fn show(&mut self, shown: Option<ShownPath>) {
        let next = match shown {
            Some(ShownPath::Known(path)) => Some(path),
            Some(ShownPath::Guess { slot, path }) => {
                let kept = self.shown.take();
                kept.filter(|kept| paths::slot_of(kept) == Some(slot))
                    .or(Some(path))
            }
            None => None,
        };
        self.shown = next;
    }

    /// What every fleet path should be now.
    fn wanted(&mut self, listed: &HashMap<String, bool>) -> BTreeMap<String, Source> {
        let radio = |slot: &u8| (rtl_path(*slot), Source::Radio);
        let mut wanted: BTreeMap<_, _> = self.slots.iter().map(radio).collect();
        let running = |path: &&String| listed.get(*path) == Some(&true);
        if let Some(shown) = self.shown.as_ref().filter(running) {
            wanted.insert(MAIN_PATH.to_string(), Source::Path(shown.clone()));
        }
        for (&slot, drone) in &mut self.drones {
            let grid = grid_path(slot);
            let ready = listed.get(&grid) == Some(&true);
            drone.observe(slot, ready, self.video.timing.away_after);
            wanted.insert(main_path(slot), drone.pull(Stream::Main, true));
            let pulled = !self.on_radio.contains(&drone.device_id);
            if let Some(dual) = drone.dual.filter(|_| pulled) {
                let stream = if dual { Stream::Grid } else { Stream::Main };
                wanted.insert(grid, drone.pull(stream, false));
            }
        }
        wanted
    }

    /// What has to change for the `listed` paths to become the `wanted` ones.
    fn changes(
        &self,
        listed: &HashMap<String, bool>,
        wanted: BTreeMap<String, Source>,
    ) -> Vec<(String, Change)> {
        let mut changes: Vec<_> = listed
            .keys()
            .filter(|name| is_fleet_path(name) && !wanted.contains_key(*name))
            .map(|name| (name.clone(), Change::Delete))
            .collect();
        for (name, source) in wanted {
            if !listed.contains_key(&name) {
                changes.push((name, Change::Add(source)));
            } else if self.applied.get(&name) != Some(&source) {
                changes.push((name, Change::Patch(source)));
            }
        }
        changes
    }

    /// Make every change at once, so one the server is slow to answer holds up
    /// none of the others.
    async fn apply(&mut self, key: &ApiKey, changes: Vec<(String, Change)>) {
        let mut calls = JoinSet::new();
        for (name, change) in changes {
            let (port, key) = (self.video.api_port, key.clone());
            calls.spawn(async move {
                let result = send(port, &key, &name, &change).await;
                (name, change, result)
            });
        }
        let failed_before = std::mem::take(&mut self.failing);
        while let Some(call) = calls.join_next().await {
            let Ok((name, change, result)) = call else {
                continue;
            };
            // Whatever a failed change left behind is unknown, so forgetting
            // the path has the next pass set it again.
            self.applied.remove(&name);
            match (result, change) {
                (Ok(()), Change::Add(source) | Change::Patch(source)) => {
                    tracing::info!(path = %name, %source, "fleet_video_path_set");
                    self.applied.insert(name, source);
                }
                (Ok(()), Change::Delete) => {
                    tracing::info!(path = %name, "fleet_video_path_removed");
                }
                (Err(e), _) => {
                    if !failed_before.contains(&name) {
                        tracing::warn!(path = %name, error = %e, "fleet_video_path_change_failed");
                    }
                    self.failing.insert(name);
                }
            }
        }
    }
}

/// One path of the media server.
pub struct Listed {
    pub name: String,
    /// It carries video now.
    pub ready: bool,
    /// What it took in since its source connected.
    pub received: u64,
}

/// Every path the media server has; `None` when it did not answer.
pub async fn list(api_port: u16, key: &ApiKey) -> Option<Vec<Listed>> {
    let route = "/v3/paths/list?itemsPerPage=1000";
    let reply = mediamtx_api::get_json(api_port, route, key).await?;
    let item = |path: &serde_json::Value| {
        Some(Listed {
            name: path["name"].as_str()?.to_string(),
            ready: path["ready"].as_bool().unwrap_or(false),
            received: path["bytesReceived"].as_u64().unwrap_or(0),
        })
    };
    Some(reply["items"].as_array()?.iter().filter_map(item).collect())
}

/// Which path carries the picture of the drone the station shows.
enum ShownPath {
    Known(String),
    /// The fleet table says nothing now.
    Guess {
        slot: u8,
        path: String,
    },
}

/// Blocking: reads the selection.
fn shown_path(
    registry: &FleetRegistry,
    table: Option<&FleetMembers>,
    selection: &Path,
) -> Option<ShownPath> {
    let drone = crate::selection::shown_of(registry, selection)?;
    let says = table
        .iter()
        .flat_map(|doc| &doc.members)
        .find(|m| m.device_id == drone.device_id)
        .and_then(|m| m.video.grid_path.clone());
    Some(match says {
        Some(path) => ShownPath::Known(path),
        None => ShownPath::Guess {
            slot: drone.slot,
            path: match &drone.lan {
                Some(_) => grid_path(drone.slot),
                None => rtl_path(drone.slot),
            },
        },
    })
}

/// Send one change to the control API.
async fn send(port: u16, key: &ApiKey, name: &str, change: &Change) -> Result<(), ChangeError> {
    match change {
        Change::Add(source) => {
            let route = format!("/v3/config/paths/add/{name}");
            mediamtx_api::post_json(port, &route, key, &source.config()).await
        }
        Change::Patch(source) => {
            let route = format!("/v3/config/paths/patch/{name}");
            mediamtx_api::patch_json(port, &route, key, &source.config()).await
        }
        Change::Delete => {
            let route = format!("/v3/config/paths/delete/{name}");
            mediamtx_api::delete(port, &route, key).await
        }
    }
}

#[cfg(test)]
mod tests;
