//! What of each drone's video reaches this ground station, from its media
//! server's path list.

use std::collections::HashMap;
use std::time::Instant;

use ados_link_model::fleet_members::{grid_path, main_path, rtl_path, MemberVideo};
use ados_protocol::mediamtx_api::{self, ApiKey};
use ados_protocol::video_status::MEDIAMTX_API_PORT;
use serde_json::Value;

use super::window::Window;

/// Every path in one page: the default page is 100.
const PATHS_QUERY: &str = "/v3/paths/list?itemsPerPage=1000";

/// The media server's path list, `None` when it did not answer.
pub async fn read_paths() -> Option<Value> {
    let key = ApiKey::load(&mediamtx_api::key_path())?;
    mediamtx_api::get_json(MEDIAMTX_API_PORT, PATHS_QUERY, &key).await
}

/// One listed path. `flow` is `None` while nothing is being received on it.
#[derive(Default)]
struct PathTrack {
    flow: Option<Flow>,
}

struct Flow {
    received: Window<u64>,
    total: u64,
    /// When bytes last arrived.
    grew_at: Instant,
}

/// The media paths over the last two seconds.
#[derive(Default)]
pub struct VideoSampler {
    paths: HashMap<String, PathTrack>,
    /// The last list could not be read, so no figure is current.
    unreadable: bool,
}

impl VideoSampler {
    /// Take one reading. A list that could not be read keeps the paths known,
    /// so one slow answer does not take a playing tile's stream name away, and
    /// leaves every figure unknown.
    pub fn observe(&mut self, list: Option<&Value>, now: Instant) {
        let items = list.and_then(|l| l.get("items")).and_then(Value::as_array);
        self.unreadable = items.is_none();
        let Some(items) = items else {
            return;
        };
        let mut paths = HashMap::with_capacity(items.len());
        for item in items {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let mut track = self.paths.remove(name).unwrap_or_default();
            let ready = item.get("ready").and_then(Value::as_bool) == Some(true);
            let total = item.get("bytesReceived").and_then(Value::as_u64);
            track.flow = match (total.filter(|_| ready), track.flow.take()) {
                (None, _) => None,
                // The same source session, still counting up.
                (Some(total), Some(mut flow)) if total >= flow.total => {
                    if total > flow.total {
                        flow.grew_at = now;
                    }
                    flow.total = total;
                    flow.received.push(now, total);
                    Some(flow)
                }
                // A new source session counts from zero.
                (Some(total), _) => {
                    let mut received = Window::default();
                    received.push(now, total);
                    Some(Flow {
                        received,
                        total,
                        grew_at: now,
                    })
                }
            };
            paths.insert(name.to_string(), track);
        }
        self.paths = paths;
    }

    /// What is being received on path `name`.
    fn flow(&self, name: &str) -> Option<&Flow> {
        let track = self.paths.get(name).filter(|_| !self.unreadable)?;
        track.flow.as_ref()
    }

    fn kbps(&self, name: &str) -> Option<f64> {
        let bytes = self.flow(name)?.received.per_second()?;
        Some(bytes * 8.0 / 1000.0)
    }

    fn age_ms(&self, names: &[&str], now: Instant) -> Option<u64> {
        let last = names.iter().filter_map(|n| self.flow(n)).map(|f| f.grew_at);
        Some(now.duration_since(last.max()?).as_millis() as u64)
    }

    /// What reaches the station of the drone on `slot` over the radio: one
    /// stream, whatever its tier.
    pub fn by_radio(&self, slot: u8, now: Instant) -> MemberVideo {
        let path = rtl_path(slot);
        let listed = self.paths.contains_key(&path);
        MemberVideo {
            grid_kbps: self.kbps(&path),
            main_kbps: None,
            last_frame_age_ms: self.age_ms(&[&path], now),
            grid_path: listed.then(|| path.clone()),
            main_path: listed.then_some(path),
        }
    }

    /// What reaches the station of the drone on `slot` over the hotspot.
    pub fn member(&self, slot: u8, now: Instant) -> MemberVideo {
        let (grid, main) = (grid_path(slot), main_path(slot));
        MemberVideo {
            grid_kbps: self.kbps(&grid),
            main_kbps: self.kbps(&main),
            last_frame_age_ms: self.age_ms(&[&grid, &main], now),
            grid_path: self.paths.contains_key(&grid).then_some(grid),
            main_path: self.paths.contains_key(&main).then_some(main),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn list(rows: &[(&str, bool, u64)]) -> Value {
        let items: Vec<Value> = rows
            .iter()
            .map(|(name, ready, bytes)| json!({"name": name, "ready": ready, "bytesReceived": bytes}))
            .collect();
        json!({"itemCount": items.len(), "pageCount": 1, "items": items})
    }

    #[test]
    fn a_rate_is_the_last_two_seconds_and_a_stopped_stream_ages() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut video = VideoSampler::default();
        for (s, bytes) in [(0, 9_000_000), (1, 9_100_000), (2, 9_200_000)] {
            video.observe(
                Some(&list(&[("d03-grid", true, bytes), ("d03-main", false, 0)])),
                at(s),
            );
        }
        let member = video.member(3, at(2));
        assert_eq!(member.grid_kbps, Some(800.0));
        assert_eq!(member.last_frame_age_ms, Some(0));
        assert_eq!(member.grid_path.as_deref(), Some("d03-grid"));
        // Listed but watched by nobody: a stream to ask for, with no rate.
        assert_eq!(member.main_path.as_deref(), Some("d03-main"));
        assert_eq!(member.main_kbps, None);

        for s in 3..6 {
            video.observe(Some(&list(&[("d03-grid", true, 9_200_000)])), at(s));
        }
        let member = video.member(3, at(5));
        assert_eq!(
            (member.grid_kbps, member.last_frame_age_ms),
            (Some(0.0), Some(3000))
        );
        assert_eq!(video.member(4, at(5)), MemberVideo::default());
    }

    #[test]
    fn a_source_that_reconnected_starts_over() {
        let t0 = Instant::now();
        let mut video = VideoSampler::default();
        for (s, bytes) in [(0, 5_000), (1, 6_000), (2, 100)] {
            video.observe(
                Some(&list(&[("d01-grid", true, bytes)])),
                t0 + Duration::from_secs(s),
            );
        }
        let member = video.member(1, t0 + Duration::from_secs(2));
        assert_eq!(
            (member.grid_kbps, member.last_frame_age_ms),
            (None, Some(0))
        );
    }

    #[test]
    fn an_unreadable_list_keeps_the_stream_names_and_no_figure() {
        let t0 = Instant::now();
        let mut video = VideoSampler::default();
        for s in 0..3 {
            video.observe(
                Some(&list(&[("d01-grid", true, 1000 * s)])),
                t0 + Duration::from_secs(s),
            );
        }
        video.observe(None, t0 + Duration::from_secs(3));
        assert_eq!(
            video.member(1, t0 + Duration::from_secs(3)),
            MemberVideo {
                grid_path: Some("d01-grid".into()),
                ..Default::default()
            }
        );
    }
}
