//! Which adapter each radio of the hotspot serves on, and as what. Pure.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ados_config::hotspot::{HotspotRadio, WifiStandard, DEFAULT_MAX_STATIONS, DEFAULT_WIDTH_MHZ};
use ados_protocol::netif::{is_onboard_wifi_driver, ApCandidate, WirelessIface};

use super::{channel, settings};

/// The ids of the automatic radios.
const AUTO: [&str; 2] = ["a", "b"];

/// Where the automatic radios run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Places {
    /// One in each block free of radar, so they do not share airtime.
    Wide,
    /// 40 MHz wide beside the long-range radio. The first two channels, best
    /// first, are theirs, the other two what each falls back to.
    Beside([u16; 4]),
}

impl Places {
    /// The channel of each automatic radio, in the order of [`AUTO`].
    fn channels(self) -> [u16; 2] {
        match self {
            Places::Wide => [36, 149],
            Places::Beside([a, b, ..]) => [a, b],
        }
    }

    /// Where each goes when the country or the adapter rules its own channel
    /// out.
    fn fallbacks(self) -> [u16; 2] {
        match self {
            Places::Wide => [149, 36],
            Places::Beside([.., a, b]) => [a, b],
        }
    }

    fn width_mhz(self) -> u16 {
        match self {
            Places::Wide => DEFAULT_WIDTH_MHZ,
            Places::Beside(_) => 40,
        }
    }
}

/// The automatic channel of an adapter that has no 5 GHz.
const AUTO_2GHZ: u16 = 6;

/// A radio that can serve, with every choice made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Serving {
    pub iface: String,
    pub mac: Option<String>,
    pub channel: u16,
    pub width_mhz: u16,
    pub standard: WifiStandard,
    pub max_stations: u32,
    /// The adapter's 802.11n and 802.11ac capability words in this band.
    pub ht: Option<u16>,
    pub vht: Option<u32>,
}

/// Why a radio cannot serve, in words an operator can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Blocked {
    /// No adapter for it; the selector names the one it wants, if any.
    Missing {
        selector: String,
    },
    FlightRadio,
    CannotHost,
    Client,
    /// The node's own Wi-Fi connection comes back on it by itself.
    Own,
    Taken,
    /// A setting or channel it cannot use.
    Refused(String),
}

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Blocked::Missing { selector } if selector.is_empty() => {
                f.write_str("No free Wi-Fi adapter that can host a hotspot is plugged in")
            }
            Blocked::Missing { selector } => {
                write!(f, "The Wi-Fi adapter {selector} is not plugged in")
            }
            Blocked::FlightRadio => f.write_str("This adapter is the long-range flight radio"),
            Blocked::CannotHost => f.write_str("This Wi-Fi adapter cannot host a hotspot"),
            Blocked::Client => {
                f.write_str("This adapter is in use for the node's own Wi-Fi connection")
            }
            Blocked::Own => f.write_str(
                "The free Wi-Fi adapter is kept for the node's own Wi-Fi connection. Choose it for a hotspot radio to use it anyway",
            ),
            Blocked::Taken => f.write_str("Another radio already uses this adapter"),
            Blocked::Refused(why) => f.write_str(why),
        }
    }
}

/// One radio of the hotspot: what was asked for, and what it serves as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub want: HotspotRadio,
    pub serve: Result<Serving, Blocked>,
}

/// What is plugged in and what it is doing.
pub(super) struct Inventory<'a> {
    pub ifaces: &'a [WirelessIface],
    /// The ones that can host a hotspot, in the order they are handed out.
    pub candidates: &'a [ApCandidate],
    pub radio_iface: Option<&'a str>,
    /// Interfaces in use as a Wi-Fi client.
    pub clients: &'a BTreeSet<String>,
    /// Interfaces kept for the node's own Wi-Fi: only a radio that names one
    /// gets it.
    pub own: &'a BTreeSet<String>,
    /// The adapter each radio id last served on.
    pub known: &'a BTreeMap<String, String>,
    pub country: &'a str,
    pub places: Places,
}

/// Plan every radio of `radios`, or, with none configured, the automatic ones.
pub(super) fn plan(radios: &[HotspotRadio], inv: &Inventory) -> Vec<Row> {
    if radios.is_empty() {
        let wanted = automatic(inv);
        return assign(&wanted, inv, true);
    }
    assign(radios, inv, false)
}

/// The automatic radios for what is plugged in: one per 5 GHz adapter, at most
/// two (a third is a spare that steps in for a lost one). A radio that served
/// before stays in the list while its adapter is away. An adapter with only
/// 2.4 GHz serves when it is all there is.
fn automatic(inv: &Inventory) -> Vec<HotspotRadio> {
    let free =
        |c: &&ApCandidate| !inv.clients.contains(&c.iface.name) && !inv.own.contains(&c.iface.name);
    let wide = inv
        .candidates
        .iter()
        .filter(free)
        .filter(|c| c.caps.hosts_5ghz())
        .count()
        .min(AUTO.len());
    let mut ids: BTreeSet<&str> = AUTO
        .iter()
        .copied()
        .filter(|id| inv.known.contains_key(*id))
        .collect();
    for id in AUTO {
        if ids.len() < wide.max(1) {
            ids.insert(id);
        }
    }
    let held: BTreeSet<&str> = inv.known.values().map(String::as_str).collect();
    let only_2ghz = wide == 0
        && inv.candidates.iter().filter(free).any(|c| {
            // With the hotspot's own adapters unplugged, a computer's built-in
            // card does not stand in for them; a board's onboard chip does.
            held.is_empty()
                || is_onboard_wifi_driver(&c.iface.driver)
                || c.iface.mac.as_deref().is_some_and(|m| held.contains(m))
        });
    AUTO.iter()
        .zip(inv.places.channels())
        .filter(|(id, _)| ids.contains(*id))
        .map(|(id, channel)| HotspotRadio {
            id: id.to_string(),
            selector: String::new(),
            channel: if only_2ghz { AUTO_2GHZ } else { channel },
            width_mhz: inv.places.width_mhz(),
            standard: WifiStandard::Ac,
            max_stations: DEFAULT_MAX_STATIONS,
        })
        .collect()
}

/// Give each radio its adapter: first the ones that name one, then the ones
/// returning to the adapter they served on, then the rest in order.
fn assign(radios: &[HotspotRadio], inv: &Inventory, auto: bool) -> Vec<Row> {
    let mut taken: BTreeSet<&str> = BTreeSet::new();
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    let mut serve: Vec<Option<Result<Serving, Blocked>>> = radios
        .iter()
        .map(|want| {
            if let Err(why) = settings::validate_radio(want) {
                return Some(Err(Blocked::Refused(why)));
            }
            if !ids.insert(&want.id) {
                let why = format!("Another radio already has the id {}", want.id);
                return Some(Err(Blocked::Refused(why)));
            }
            if want.selector.is_empty() {
                return None;
            }
            Some(named(want, inv).and_then(|found| {
                if !taken.insert(&found.iface.name) {
                    return Err(Blocked::Taken);
                }
                serving(want, found, inv.country)
            }))
        })
        .collect();
    for returning in [true, false] {
        for (want, slot) in radios.iter().zip(&mut serve) {
            if slot.is_some() {
                continue;
            }
            let last = inv.known.get(&want.id);
            let fits = |c: &&ApCandidate| {
                !taken.contains(c.iface.name.as_str())
                    && !inv.clients.contains(&c.iface.name)
                    && !inv.own.contains(&c.iface.name)
                    && has_band(c, want.channel)
                    && (!returning || (last.is_some() && c.iface.mac.as_ref() == last))
            };
            if let Some(found) = inv.candidates.iter().find(fits) {
                taken.insert(&found.iface.name);
                *slot = Some(if auto {
                    serving_auto(want, found, inv)
                } else {
                    serving(want, found, inv.country)
                });
            }
        }
    }
    let any_in =
        |set: &BTreeSet<String>| inv.candidates.iter().any(|c| set.contains(&c.iface.name));
    let (joined, own) = (any_in(inv.clients), any_in(inv.own));
    // A radio whose adapter was pulled waits for that one.
    let pulled = |id: &str| {
        inv.known
            .get(id)
            .is_some_and(|mac| !inv.ifaces.iter().any(|i| i.mac.as_ref() == Some(mac)))
    };
    radios
        .iter()
        .zip(serve)
        .map(|(want, slot)| Row {
            want: want.clone(),
            serve: slot.unwrap_or_else(|| {
                Err(if joined && !pulled(&want.id) {
                    Blocked::Client
                } else if own && !pulled(&want.id) {
                    Blocked::Own
                } else {
                    Blocked::Missing {
                        selector: String::new(),
                    }
                })
            }),
        })
        .collect()
}

/// Whether `want` names `iface`, by USB port or by address.
pub(super) fn names(want: &HotspotRadio, iface: &WirelessIface) -> bool {
    !want.selector.is_empty()
        && (iface.usb_path.as_deref() == Some(want.selector.as_str())
            || iface
                .mac
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case(&want.selector)))
}

/// The adapter a radio names, if it can serve.
fn named<'a>(want: &HotspotRadio, inv: &Inventory<'a>) -> Result<&'a ApCandidate, Blocked> {
    let Some(iface) = inv.ifaces.iter().find(|i| names(want, i)) else {
        return Err(Blocked::Missing {
            selector: want.selector.clone(),
        });
    };
    if iface.is_flight_radio(inv.radio_iface) {
        return Err(Blocked::FlightRadio);
    }
    if inv.clients.contains(&iface.name) {
        return Err(Blocked::Client);
    }
    inv.candidates
        .iter()
        .find(|c| c.iface.name == iface.name)
        .ok_or(Blocked::CannotHost)
}

fn has_band(candidate: &ApCandidate, on_channel: u16) -> bool {
    if channel::is_2ghz(on_channel) {
        candidate.caps.hosts_2ghz()
    } else {
        candidate.caps.hosts_5ghz()
    }
}

/// [`serving`] on the radio's own automatic channel, or on its fallback where
/// the country or the adapter rules the first out.
fn serving_auto(
    want: &HotspotRadio,
    found: &ApCandidate,
    inv: &Inventory,
) -> Result<Serving, Blocked> {
    serving(want, found, inv.country).or_else(|first| {
        let usual = inv.places.channels();
        usual
            .iter()
            .position(|channel| *channel == want.channel)
            .and_then(|at| {
                let other = HotspotRadio {
                    channel: inv.places.fallbacks()[at],
                    ..want.clone()
                };
                serving(&other, found, inv.country).ok()
            })
            .ok_or(first)
    })
}

/// What `want` comes to on this adapter: the width and the standard are
/// narrowed to what the channel and the adapter allow.
fn serving(want: &HotspotRadio, found: &ApCandidate, country: &str) -> Result<Serving, Blocked> {
    let channel = want.channel;
    let on_2ghz = channel::is_2ghz(channel);
    let band = if on_2ghz {
        found.caps.band_2ghz.as_ref()
    } else {
        found.caps.band_5ghz.as_ref()
    };
    let Some(band) = band else {
        let missing = if on_2ghz { "2.4 GHz" } else { "5 GHz" };
        let why = format!("This Wi-Fi adapter has no {missing}");
        return Err(Blocked::Refused(why));
    };
    let standard = match want.standard {
        _ if on_2ghz || band.vht.is_none() => WifiStandard::N,
        WifiStandard::Ax if !band.he_ap => WifiStandard::Ac,
        asked => asked,
    };
    // 80 MHz came with 802.11ac.
    let want_width = if standard == WifiStandard::N {
        want.width_mhz.min(40)
    } else {
        want.width_mhz
    };
    let Some(width_mhz) = channel::fit_width(channel, want_width, band) else {
        return Err(Blocked::Refused(format!(
            "Channel {channel} is not open to this Wi-Fi adapter (country {country})"
        )));
    };
    Ok(Serving {
        iface: found.iface.name.clone(),
        mac: found.iface.mac.clone(),
        channel,
        width_mhz,
        standard,
        max_stations: want.max_stations,
        ht: band.ht,
        vht: band.vht,
    })
}
