//! The ground station's fleet (`GET /api/v1/ground-station/fleet/members`) and
//! its live join file (`GET /api/v1/ground-station/fleet/invite`), with the
//! words the Fleet tab shows for them. A value the ground station could not
//! read stays `None` and is drawn as `—`, never as zero.

use serde::Deserialize;

/// How a drone reaches the ground station.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Bearer {
    Wifi,
    Rtl,
    #[default]
    None,
}

/// The whole document.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct Fleet {
    pub members: Vec<Member>,
    /// The drone the ground station's own cockpit, controller and screen are
    /// on; `None` with several drones and none chosen.
    #[serde(default)]
    pub selected: Option<String>,
    pub summary: Summary,
    #[serde(default)]
    pub hotspots: Vec<Hotspot>,
    /// The Wi-Fi router the fleet also runs over; `None` while it is off.
    #[serde(default)]
    pub router: Option<Router>,
    #[serde(default)]
    pub radio_groups: Vec<RadioGroup>,
    #[serde(default)]
    pub reserved: Vec<Reserved>,
}

/// The slot of a removed drone that did not confirm, so that no new drone gets
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct Reserved {
    pub slot: u8,
    pub device_id: String,
    pub name: String,
    /// Why it did not confirm, in the ground station's own words.
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Summary {
    pub drones: u32,
    pub wifi: u32,
    pub rtl: u32,
    pub offline: u32,
    pub focus_used: u32,
    pub focus_max: u32,
}

/// One hotspot radio.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct Hotspot {
    pub id: String,
    pub up: bool,
    /// Why it is not up, in the ground station's own words.
    pub error: Option<String>,
    pub channel: Option<u16>,
    pub width_mhz: Option<u16>,
    pub stations: Option<u32>,
    pub max_stations: Option<u32>,
    pub busy_pct: Option<f64>,
}

/// The fleet's Wi-Fi router.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct Router {
    pub ssid: String,
    /// The ground station's own address on it.
    pub addr: Option<String>,
    /// Why drones cannot use it, in the ground station's own words.
    pub problem: Option<String>,
    pub aps: Vec<RouterAp>,
}

/// One access point of the router, as its drones report it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct RouterAp {
    pub bssid: String,
    pub drones: u32,
    /// How many quality steps its drones send less because of it.
    pub down: u32,
}

impl RouterAp {
    /// The end of its BSSID, which tells the access points of one router apart.
    pub fn label(&self) -> &str {
        let cut = self.bssid.len().saturating_sub(5);
        self.bssid.get(cut..).unwrap_or(&self.bssid)
    }
}

/// One long-range radio channel and the adapters on it.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct RadioGroup {
    pub id: String,
    pub channel: Option<u16>,
    pub drones: Option<u32>,
    pub busy_pct: Option<f64>,
    pub loss_pct: Option<f64>,
    pub adapters: Vec<RadioAdapter>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct RadioAdapter {
    pub id: String,
    pub role: String,
    pub up: bool,
}

/// One drone.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct Member {
    pub device_id: String,
    pub slot: u8,
    pub name: String,
    pub bearer: Bearer,
    pub ap_id: Option<String>,
    /// Its Wi-Fi is the router's, not one of the hotspots'.
    pub via_router: bool,
    pub group: Option<String>,
    /// It is changing its radio group, whoever asked for it.
    pub moving: bool,
    pub armed: Option<bool>,
    /// Charge left, 0-100.
    pub battery_pct: Option<f64>,
    pub system_id: Option<u8>,
    pub system_id_conflict: bool,
    pub signal_dbm: Option<i32>,
    pub rx_mbps: Option<f64>,
    pub retry_pct: Option<f64>,
    pub tier: Option<String>,
    pub tier_pinned: bool,
    pub focus: bool,
    pub video: Video,
    pub detections_hz: Option<f64>,
    pub last_seen_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct Video {
    pub grid_kbps: Option<f64>,
    pub main_kbps: Option<f64>,
    pub last_frame_age_ms: Option<u64>,
}

/// The live join file, without its secrets.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
pub struct Invite {
    pub active: bool,
    /// Unix seconds.
    pub expires_at: Option<u64>,
    pub uses: u32,
    pub max_uses: u32,
}

/// A radio's id as a label: `a` reads `A`, a longer id stays as written.
pub fn radio_label(id: &str) -> String {
    if id.len() == 1 {
        id.to_ascii_uppercase()
    } else {
        id.to_string()
    }
}

impl Fleet {
    pub fn member(&self, device_id: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.device_id == device_id)
    }

    /// The name of a drone, or its id once it has left the fleet.
    pub fn name_of(&self, device_id: &str) -> String {
        self.member(device_id)
            .map_or_else(|| device_id.to_string(), Member::label)
    }

    /// The ground station's clock as its own readings show it: a linked drone
    /// is heard many times a second, so the newest time any was heard is now.
    /// `None` with no drone linked.
    pub fn station_now_ms(&self) -> Option<u64> {
        self.members
            .iter()
            .filter(|m| m.bearer != Bearer::None)
            .filter_map(|m| m.last_seen_ms)
            .max()
    }
}

impl Member {
    /// Its name, or its device id when it has none.
    pub fn label(&self) -> String {
        if self.name.is_empty() {
            self.device_id.clone()
        } else {
            self.name.clone()
        }
    }

    /// `Wi-Fi A`, `Router`, `RTL g1`, `offline`, or `moving` between radio groups.
    pub fn link(&self) -> String {
        if self.moving {
            return "moving".into();
        }
        let (word, id) = match self.bearer {
            Bearer::Wifi if self.via_router => return "Router".into(),
            Bearer::Wifi => ("Wi-Fi", self.ap_id.as_deref()),
            Bearer::Rtl => ("RTL", self.group.as_deref()),
            Bearer::None => return "offline".into(),
        };
        match id {
            Some(id) => format!("{word} {}", radio_label(id)),
            None => word.into(),
        }
    }

    /// The tier an operator fixed, while it is the one in force: focus lifts a
    /// drone to full quality over it, and the long-range radio does not carry
    /// it.
    pub fn fixed_tier(&self) -> Option<&str> {
        self.tier
            .as_deref()
            .filter(|t| self.tier_pinned && self.bearer != Bearer::Rtl && *t != "main")
    }

    /// The rate of the stream its tier names: the full-quality one for `main`,
    /// else the always-on one.
    pub fn video_kbps(&self) -> Option<f64> {
        if self.tier.as_deref() == Some("main") {
            self.video.main_kbps
        } else {
            self.video.grid_kbps
        }
    }
}

/// `now`, `45s`, `12m`, `3h` or `9d`: at most four columns.
pub fn age(ms: u64) -> String {
    match ms / 1000 {
        0..=1 => "now".into(),
        s @ 2..=59 => format!("{s}s"),
        s @ 60..=3599 => format!("{}m", s / 60),
        s @ 3600..=86_399 => format!("{}h", s / 3600),
        s => format!("{}d", (s / 86_400).min(999)),
    }
}

/// Time left as `23h 41m`, `41m` or `<1m`.
pub fn time_left(secs: u64) -> String {
    match (secs / 3600, secs % 3600 / 60) {
        (0, 0) => "<1m".into(),
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m:02}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_body_that_is_not_the_fleet_is_refused_rather_than_read_as_empty() {
        assert!(serde_json::from_value::<Fleet>(json!({})).is_err());
        assert!(serde_json::from_value::<Fleet>(json!({"members": null})).is_err());
    }

    #[test]
    fn the_rate_shown_is_the_one_of_the_stream_the_tier_names() {
        let mut m = Member {
            video: Video {
                grid_kbps: Some(800.0),
                ..Default::default()
            },
            tier: Some("grid".into()),
            // Watched, but off the hotspot the tier stays what it was.
            focus: true,
            ..Default::default()
        };
        assert_eq!(m.video_kbps(), Some(800.0));
        m.tier = Some("main".into());
        assert_eq!(m.video_kbps(), None);
    }

    #[test]
    fn a_fixed_tier_is_not_claimed_while_another_one_is_in_force() {
        let mut m = Member {
            tier: Some("low".into()),
            tier_pinned: true,
            bearer: Bearer::Wifi,
            ..Default::default()
        };
        assert_eq!(m.fixed_tier(), Some("low"));
        m.tier = Some("main".into());
        assert_eq!(m.fixed_tier(), None);
        m.tier = Some("thumb".into());
        m.bearer = Bearer::Rtl;
        assert_eq!(m.fixed_tier(), None);
    }

    #[test]
    fn the_station_clock_ignores_drones_that_are_not_linked() {
        let member = |bearer, seen| Member {
            bearer,
            last_seen_ms: Some(seen),
            ..Default::default()
        };
        let mut fleet = Fleet {
            members: vec![member(Bearer::None, 9_000), member(Bearer::Wifi, 7_000)],
            ..Default::default()
        };
        assert_eq!(fleet.station_now_ms(), Some(7_000));
        fleet.members.pop();
        assert_eq!(fleet.station_now_ms(), None);
    }

    #[test]
    fn ages_and_time_left_stay_short() {
        assert_eq!(
            [900, 45_000, 59 * 60_000, 3 * 3_600_000, 200_000_000].map(age),
            ["now", "45s", "59m", "3h", "2d"]
        );
        assert_eq!(
            [59, 61, 3_599, 85_260].map(time_left),
            ["<1m", "1m", "59m", "23h 41m"]
        );
    }
}
