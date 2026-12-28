//! Tab identities: digit order, labels, and per-profile visibility.

/// The tabs, in digit order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabId {
    Overview,
    Vehicle,
    Link,
    Video,
    Params,
    Extensions,
    Logs,
    System,
    Settings,
    Fleet,
}

impl TabId {
    pub const ALL: [TabId; 10] = [
        TabId::Overview,
        TabId::Vehicle,
        TabId::Link,
        TabId::Video,
        TabId::Params,
        TabId::Extensions,
        TabId::Logs,
        TabId::System,
        TabId::Settings,
        TabId::Fleet,
    ];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    /// The key that opens the tab: `1` to `9`, then `0`.
    pub fn digit(self) -> char {
        char::from(b'0' + ((self.index() + 1) % 10) as u8)
    }

    /// The name stored as `last_tab` in the preferences.
    pub fn name(self) -> &'static str {
        match self {
            TabId::Overview => "overview",
            TabId::Vehicle => "vehicle",
            TabId::Link => "link",
            TabId::Video => "video",
            TabId::Params => "params",
            TabId::Extensions => "extensions",
            TabId::Logs => "logs",
            TabId::System => "system",
            TabId::Settings => "settings",
            TabId::Fleet => "fleet",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name)
    }

    /// The tab-bar label; slot 2 reads "Ground" on a ground station.
    pub fn label(self, profile: &str) -> &'static str {
        match self {
            TabId::Overview => "Overview",
            TabId::Vehicle if profile == "ground_station" => "Ground",
            TabId::Vehicle => "Vehicle",
            // One name for the radio page on every surface (the cockpit rail,
            // the dashboard sidebar and here).
            TabId::Link => "Radio link",
            TabId::Video => "Video",
            TabId::Params => "Params",
            TabId::Extensions => "Extensions",
            TabId::Logs => "Agent logs",
            TabId::System => "System",
            TabId::Settings => "Settings",
            TabId::Fleet => "Fleet",
        }
    }

    /// The tab's icon in the active glyph preset. Slot 2 on a ground station
    /// is the station itself, so it draws a ground glyph rather than the
    /// aircraft the Vehicle tab uses.
    pub fn icon(self, sym: &crate::symbols::Symbols, profile: &str) -> &'static str {
        if self == TabId::Vehicle && profile == "ground_station" {
            return match sym.name {
                "nerd" => "\u{f02dc}", // md-home
                "unicode" => "⌂",
                _ => "",
            };
        }
        sym.tab_icons[self.index()]
    }

    /// The short label used below 100 columns.
    pub fn short(self, profile: &str) -> &'static str {
        match self {
            TabId::Overview => "Ovw",
            TabId::Vehicle if profile == "ground_station" => "Gnd",
            TabId::Vehicle => "Veh",
            TabId::Link => "Lnk",
            TabId::Video => "Vid",
            TabId::Params => "Prm",
            TabId::Extensions => "Ext",
            TabId::Logs => "Log",
            TabId::System => "Sys",
            TabId::Settings => "Set",
            TabId::Fleet => "Flt",
        }
    }

    /// Whether the tab shows on a node with this profile. An unreported or
    /// undecided profile shows every tab, matching the web dashboard, except
    /// Fleet: only a node known to be a ground station has one.
    pub fn visible(self, profile: &str) -> bool {
        if self == TabId::Fleet {
            return profile == "ground_station";
        }
        if !matches!(profile, "drone" | "ground_station" | "visor") {
            return true;
        }
        match self {
            TabId::Vehicle => true,
            TabId::Link => matches!(profile, "drone" | "ground_station"),
            TabId::Video | TabId::Params => matches!(profile, "drone" | "visor"),
            _ => true,
        }
    }
}

/// The display name of a profile, for refusal toasts.
pub fn profile_label(profile: &str) -> &str {
    match profile {
        "ground_station" => "ground station",
        "" => "node that has not reported its profile",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbols::{NERD, UNICODE};

    #[test]
    fn every_tab_has_its_own_digit_and_fleet_is_zero() {
        let digits: String = TabId::ALL.into_iter().map(TabId::digit).collect();
        assert_eq!(digits, "1234567890");
        assert_eq!(TabId::Fleet.digit(), '0');
    }

    #[test]
    fn the_radio_page_has_one_name_and_the_ground_slot_a_ground_glyph() {
        assert_eq!(TabId::Link.label("ground_station"), "Radio link");
        assert_eq!(TabId::Link.label("drone"), "Radio link");
        assert_eq!(TabId::Vehicle.icon(&UNICODE, "ground_station"), "⌂");
        assert_eq!(TabId::Vehicle.icon(&UNICODE, "drone"), "✈");
        assert_ne!(
            TabId::Vehicle.icon(&NERD, "ground_station"),
            TabId::Vehicle.icon(&NERD, "drone")
        );
    }
}
