//! The operator's Wi-Fi router in the fleet document.
//!
//! This station reaches it by cable and hears nothing of its radio. Which access
//! point a drone is on, and how well it hears that, is the drone's own word.
//!
//! [`Track`] is what stays known of a drone that does not answer: the worse a link
//! is, the fewer answers there are to judge it by.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ados_link_model::fleet_members::{RouterApView, RouterView};
use ados_net::fleet_router::FleetRouter;

use super::air::StationAir;
use super::poll::WifiSaid;
use crate::routes::gs_fleet_quality::verdict::router_ap_id;
use crate::routes::gs_fleet_quality::Polls;

/// How long a drone that answers without naming its access point still counts as
/// on the last one: a read of its Wi-Fi driver may fail now and then.
const UNNAMED_FOR: Duration = Duration::from_secs(10);
/// A drone without an answer for this long is gone and says nothing about its
/// access point.
const GONE_AFTER: Duration = Duration::from_secs(30);

/// How a drone's status polls went, and the access point it is on.
#[derive(Debug, Clone, Default)]
pub struct Track {
    pub polls: Polls,
    /// The access point it named last, lowercase.
    bssid: Option<String>,
    /// Since when it answers without naming one.
    unnamed: Option<Instant>,
    /// When it last answered; before the first answer, when it was first asked.
    heard: Option<Instant>,
}

impl Track {
    /// It answered the poll of `sent` at `now` and said `said`.
    pub fn answered(&mut self, sent: Instant, now: Instant, said: &WifiSaid) {
        self.polls.answered(sent, now.duration_since(sent));
        self.heard = Some(now);
        match said.bssid.as_deref().filter(|bssid| !bssid.is_empty()) {
            Some(bssid) => {
                self.bssid = Some(bssid.to_ascii_lowercase());
                self.unnamed = None;
            }
            None => {
                let since = *self.unnamed.get_or_insert(now);
                if now.duration_since(since) >= UNNAMED_FOR {
                    self.bssid = None;
                }
            }
        }
    }

    /// No answer to the poll of `sent` came in time.
    pub fn lost(&mut self, sent: Instant) {
        self.polls.lost(sent);
        self.heard.get_or_insert(sent);
    }

    pub fn is_gone(&self, now: Instant) -> bool {
        let silent = |at| now.saturating_duration_since(at);
        self.heard.is_none_or(|at| silent(at) >= GONE_AFTER)
    }

    pub fn ap_id(&self) -> Option<String> {
        self.bssid.as_deref().map(router_ap_id)
    }
}

/// A drone that joined over the router.
#[derive(Debug, Clone, Default)]
pub struct OnRouter {
    pub track: Track,
    /// It answers now.
    pub answers: bool,
}

/// A drone's own figures as this station would read them on a hotspot: what the
/// drone sends is what arrives here.
pub fn air(said: &WifiSaid) -> StationAir {
    StationAir {
        signal_dbm: said.signal_dbm,
        rx_mbps: said.tx_mbps,
        retry_pct: said.retry_pct,
    }
}

/// `router` and the access points that carry those of `drones` that answer. What
/// each has taken off their video is not decided yet.
pub fn view(router: &FleetRouter, drones: &[Option<OnRouter>]) -> RouterView {
    let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
    let answering = drones.iter().flatten().filter(|d| d.answers);
    for bssid in answering.filter_map(|d| d.track.bssid.as_deref()) {
        *counts.entry(bssid).or_default() += 1;
    }
    let aps = counts.into_iter().map(|(bssid, drones)| RouterApView {
        bssid: bssid.to_string(),
        down: 0,
        drones,
        id: router_ap_id(bssid),
    });
    RouterView {
        addr: router.station.as_ref().ok().map(|station| station.addr),
        aps: aps.collect(),
        problem: router.station.as_ref().err().cloned(),
        ssid: router.ssid.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_that_names_no_access_point_leaves_the_drone_on_its_own() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let named = |bssid: &str| WifiSaid {
            bssid: Some(bssid.into()),
            ..Default::default()
        };
        let mut track = Track::default();
        track.answered(at(0), at(0), &named("02:00:00:00:01:0A"));
        let ap = Some("router-02000000010a".to_string());
        assert_eq!(track.ap_id(), ap);
        // It was silent for a minute and then names none.
        (1..60).for_each(|s| track.lost(at(s)));
        for s in 60..70 {
            track.answered(at(s), at(s), &WifiSaid::default());
            assert_eq!(track.ap_id(), ap);
        }
        track.answered(at(70), at(70), &WifiSaid::default());
        assert_eq!(track.ap_id(), None);
        track.answered(at(71), at(71), &named("02:00:00:00:01:0b"));
        assert_eq!(track.ap_id().as_deref(), Some("router-02000000010b"));
    }

    #[test]
    fn a_drone_is_gone_half_a_minute_after_its_last_answer() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut track = Track::default();
        assert!(track.is_gone(t0), "never asked");
        track.lost(at(0));
        assert!(!track.is_gone(at(29)) && track.is_gone(at(30)));
        track.answered(at(40), at(40), &WifiSaid::default());
        track.lost(at(50));
        assert!(!track.is_gone(at(69)) && track.is_gone(at(70)));
    }
}
