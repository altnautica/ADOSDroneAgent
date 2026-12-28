//! What a Wi-Fi radio can do, read from `iw phy`.
//!
//! Pure: the caller runs the command. Capability words are kept as the hex the
//! driver reports, because the text under them is worded differently by every
//! `iw` release.

/// Whether a radio may start a network on a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelState {
    Usable,
    /// The radio may only answer there, never transmit first. A radio with no
    /// country set reports this for all of 5 GHz; an Intel card always does.
    NoInitiate,
    /// Shared with radar: a network has to listen first and leave on demand.
    Radar,
    Disabled,
}

/// One channel a radio lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhyChannel {
    pub number: u16,
    pub state: ChannelState,
}

/// What a radio can do in one band.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Band {
    /// The 802.11n capability word.
    pub ht: Option<u16>,
    /// The 802.11ac capability word.
    pub vht: Option<u32>,
    /// Whether it supports 802.11ax as an access point.
    pub he_ap: bool,
    pub channels: Vec<PhyChannel>,
}

impl Band {
    /// Whether a network may be started on `channel`.
    pub fn usable(&self, channel: u16) -> bool {
        self.channels
            .iter()
            .any(|c| c.number == channel && c.state == ChannelState::Usable)
    }

    fn any_usable(&self) -> bool {
        self.channels
            .iter()
            .any(|c| c.state == ChannelState::Usable)
    }
}

/// One wiphy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhyCaps {
    /// `phy0`.
    pub name: String,
    /// Whether access point is one of its interface modes.
    pub ap: bool,
    pub band_2ghz: Option<Band>,
    pub band_5ghz: Option<Band>,
}

impl PhyCaps {
    /// Whether it can host a hotspot in 5 GHz.
    pub fn hosts_5ghz(&self) -> bool {
        self.ap && self.band_5ghz.as_ref().is_some_and(Band::any_usable)
    }

    /// Whether it can host a hotspot in 2.4 GHz.
    pub fn hosts_2ghz(&self) -> bool {
        self.ap && self.band_2ghz.as_ref().is_some_and(Band::any_usable)
    }

    /// Store a finished band under the frequencies it listed. 6 GHz has no
    /// field: the hotspot never uses it.
    fn keep(&mut self, band: Option<(Band, u32)>) {
        match band {
            Some((band, mhz)) if (2400..2500).contains(&mhz) => self.band_2ghz = Some(band),
            Some((band, mhz)) if (5000..5925).contains(&mhz) => self.band_5ghz = Some(band),
            _ => {}
        }
    }
}

/// Every wiphy in `iw phy` (or `iw list`) output.
pub fn parse(text: &str) -> Vec<PhyCaps> {
    let mut out = Vec::new();
    let mut phy: Option<PhyCaps> = None;
    // The band being read and the first frequency it listed.
    let mut band: Option<(Band, u32)> = None;
    let mut in_modes = false;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix("Wiphy ") {
            if let Some(mut done) = phy.take() {
                done.keep(band.take());
                out.push(done);
            }
            phy = Some(PhyCaps {
                name: name.trim().to_string(),
                ..PhyCaps::default()
            });
            in_modes = false;
            continue;
        }
        let Some(phy) = phy.as_mut() else { continue };
        if line == "Supported interface modes:" {
            in_modes = true;
            continue;
        }
        if in_modes {
            match line.strip_prefix("* ") {
                Some(mode) => {
                    phy.ap |= mode == "AP";
                    continue;
                }
                None => in_modes = false,
            }
        }
        if line.starts_with("Band ") && line.ends_with(':') {
            phy.keep(band.take());
            band = Some((Band::default(), 0));
            continue;
        }
        let Some((band, first_mhz)) = band.as_mut() else {
            continue;
        };
        if let Some(word) = line.strip_prefix("Capabilities: 0x") {
            band.ht = u16::from_str_radix(word.trim(), 16).ok();
        } else if let Some(word) = line.strip_prefix("VHT Capabilities (0x") {
            let hex = word.split(')').next().unwrap_or_default();
            band.vht = u32::from_str_radix(hex, 16).ok();
        } else if let Some(types) = line.strip_prefix("HE Iftypes:") {
            band.he_ap |= types.split([' ', ',', '/']).any(|t| t == "AP");
        } else if let Some((mhz, channel)) = parse_channel(line) {
            if *first_mhz == 0 {
                *first_mhz = mhz;
            }
            band.channels.push(channel);
        }
    }
    if let Some(mut done) = phy {
        done.keep(band);
        out.push(done);
    }
    out
}

/// `* 5180 MHz [36] (23.0 dBm)`, with any restriction in a later bracket. Newer
/// releases print the frequency with a decimal.
fn parse_channel(line: &str) -> Option<(u32, PhyChannel)> {
    let rest = line.strip_prefix("* ")?;
    let (mhz, rest) = rest.split_once(" MHz [")?;
    let (number, flags) = rest.split_once(']')?;
    let state = if flags.contains("disabled") {
        ChannelState::Disabled
    } else if flags.contains("radar detection") {
        ChannelState::Radar
    } else if flags.contains("no IR") || flags.contains("passive scan") {
        ChannelState::NoInitiate
    } else {
        ChannelState::Usable
    };
    let channel = PhyChannel {
        number: number.parse().ok()?,
        state,
    };
    Some((mhz.split('.').next()?.parse().ok()?, channel))
}

#[cfg(test)]
#[path = "phy_tests.rs"]
mod tests;
