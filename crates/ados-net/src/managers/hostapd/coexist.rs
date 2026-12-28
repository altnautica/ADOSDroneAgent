//! Sharing 5 GHz with the long-range radio.
//!
//! On a station with a long-range radio the automatic radios run 40 MHz wide,
//! side by side in the block the flight link leaves ([`plan::Places::Beside`]),
//! however many channels it receives on. They do so from the first start, so a
//! second radio group finds its room already made. A radio an operator
//! configured stays where it was put; one that shares a channel with the
//! long-range radio is reported.
//!
//! Changing places restarts the hotspot, so it waits while a drone may be armed.
//! Which places are in use is kept beside the hostapd configs: a daemon that
//! restarts in flight must plan what is on the air, whatever it can read of the
//! groups at that moment.

use super::plan::{Places, Row};
use super::*;

/// The channels in use, best first, while the radios run beside the long-range
/// radio.
const SAVED: &str = "beside-radio-groups";

/// Every 40 MHz place a hotspot may use.
const PLACES: [u16; 4] = [36, 44, 149, 157];

/// The width of one of them. The long-range radio's channels are 20 MHz wide.
const PLACE_MHZ: u16 = 40;

impl Places {
    /// The places beside a long-range radio on `flight`, best first: clear of
    /// its channels and out of its block, then only clear of its channels.
    fn beside(flight: &BTreeSet<u16>) -> Self {
        let mut ranked = PLACES;
        ranked.sort_by_key(|place| {
            let covers = channel::span(*place, PLACE_MHZ)
                .is_some_and(|(first, last)| flight.range(first..=last).next().is_some());
            let block = if *place < 149 { 36..=48 } else { 149..=165 };
            let same_block = flight.range(block).next().is_some();
            (covers, same_block)
        });
        Self::Beside(ranked)
    }

    pub(super) fn saved(dir: &std::path::Path) -> Self {
        let text = std::fs::read_to_string(dir.join(SAVED)).unwrap_or_default();
        let ranked: Vec<u16> = text
            .split_whitespace()
            .filter_map(|c| c.parse().ok())
            .filter(|c| PLACES.contains(c))
            .collect();
        ranked.try_into().map_or(Self::Wide, Self::Beside)
    }

    fn save(self, dir: &std::path::Path) {
        let Self::Beside(ranked) = self else { return };
        let text = ranked.map(|c| c.to_string()).join(" ");
        if let Err(error) = write_with_mode(&dir.join(SAVED), &text, 0o644) {
            warn!(%error, "hotspot_places_not_saved");
        }
    }
}

impl HostapdManager {
    /// The channels the long-range radio receives on. From the next pass the
    /// automatic radios keep clear of them.
    pub fn set_radio_groups(&mut self, channels: BTreeSet<u16>) {
        self.wanted_places = Places::beside(&channels);
        self.group_channels = channels;
    }

    /// Before the long-range radio has said what it runs on, and with no places
    /// kept from an earlier start, a station that has one starts clear of the
    /// channel it is configured for.
    pub(super) fn expect_radio(&mut self) {
        if self.adapters.flight_radio
            && self.group_channels.is_empty()
            && self.wanted_places == Places::Wide
        {
            self.set_radio_groups([self.config.flight_channel].into());
        }
    }

    /// Take up the wanted places if that costs no armed drone its link: `rows`
    /// is the plan in the present places, `next` the one in the wanted ones.
    pub(super) async fn settle_places(
        &mut self,
        rows: Vec<Row>,
        next: Vec<Row>,
        on: bool,
        armed: bool,
    ) -> Vec<Row> {
        let waits = on && armed && next != rows && self.is_running().await;
        if waits != self.change_waits {
            self.change_waits = waits;
            info!(waits, "hotspot_channel_change_waits_for_disarm");
        }
        if waits {
            return rows;
        }
        self.places = self.wanted_places;
        self.places.save(&self.paths.hostapd_dir);
        next
    }

    /// Whether a radio of the hotspot runs, one an earlier process started
    /// included.
    async fn is_running(&self) -> bool {
        for id in self.known.keys() {
            if self.is_unit_active(&netif::hostapd_unit(id)).await {
                return true;
            }
        }
        false
    }

    /// The change that waits for every drone to be disarmed, in words for the
    /// operator.
    pub fn pending(&self) -> Option<String> {
        self.change_waits.then(|| {
            "The hotspot will change channel to make room for the long-range radio once every drone is disarmed".to_string()
        })
    }

    /// Radios that share a channel with the long-range radio, in words for the
    /// operator. Nothing while a change is pending: it is what ends it.
    pub fn warnings(&self) -> Vec<String> {
        if self.change_waits {
            return Vec::new();
        }
        self.rows
            .iter()
            .filter_map(|row| {
                let serving = row.serve.as_ref().ok()?;
                let (first, last) = channel::span(serving.channel, serving.width_mhz)?;
                let shared: Vec<String> = self
                    .group_channels
                    .range(first..=last)
                    .map(u16::to_string)
                    .collect();
                (!shared.is_empty()).then(|| {
                    format!(
                        "Hotspot radio {} on channel {} ({} MHz) overlaps the long-range radio on channel {}",
                        row.want.id,
                        serving.channel,
                        serving.width_mhz,
                        shared.join(", ")
                    )
                })
            })
            .collect()
    }
}
