//! The board this node runs on: its published identity, and the display and
//! button wiring its board profile declares.

use std::path::Path;

use ados_hal_probe::board_sidecar::{
    read_sidecar, BoardFingerprint, ButtonPins, BOARD_PROFILE_YAML,
};
use serde::Deserialize;

/// A panel the board can drive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct BoardDisplay {
    pub id: String,
    #[serde(default)]
    pub controller: Option<String>,
    #[serde(default)]
    pub touch_chip: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Displays {
    #[serde(default)]
    supported: Vec<BoardDisplay>,
}

#[derive(Debug, Deserialize)]
struct GpioButton {
    pin: u32,
}

/// The wiring slice of a board profile.
#[derive(Debug, Default, Deserialize)]
struct Wiring {
    #[serde(default)]
    displays: Displays,
    #[serde(default)]
    buttons: Option<ButtonPins>,
    #[serde(default)]
    gpio_buttons: Vec<GpioButton>,
}

/// The names a forced board may take: every board profile there is.
pub fn known_profiles() -> impl Iterator<Item = &'static str> {
    BOARD_PROFILE_YAML.iter().map(|(name, _)| *name)
}

fn wiring(profile: &str) -> Option<Wiring> {
    let (_, yaml) = BOARD_PROFILE_YAML
        .iter()
        .find(|(name, _)| *name == profile)?;
    serde_norway::from_str(yaml)
        .inspect_err(|error| tracing::warn!(profile, %error, "board profile unreadable"))
        .ok()
}

/// The board identity the supervisor published and what its profile wires.
#[derive(Debug, Clone, Default)]
pub struct Board {
    pub identity: Option<BoardFingerprint>,
    pub displays: Vec<BoardDisplay>,
    /// The GPIO lines of the front-panel buttons.
    pub buttons: Vec<u32>,
}

impl Board {
    /// Read the published identity at `sidecar`. Blocking.
    pub fn read(sidecar: &Path) -> Self {
        let Some(identity) = read_sidecar(sidecar) else {
            return Self::default();
        };
        let wiring = wiring(&identity.profile).unwrap_or_default();
        Self {
            identity: Some(identity),
            displays: wiring.displays.supported,
            buttons: match wiring.buttons {
                Some(roles) => roles.pins().to_vec(),
                None => wiring.gpio_buttons.iter().map(|b| b.pin).collect(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_board_profile_yields_its_wiring() {
        for name in known_profiles() {
            assert!(wiring(name).is_some(), "{name}");
        }
        assert!(wiring("no-such-board").is_none());
    }

    #[test]
    fn a_board_lists_its_panels_and_buttons() {
        let w = wiring("rpi4b").unwrap();
        let panel = &w.displays.supported[0];
        assert_eq!(panel.id, "waveshare35a");
        assert_eq!(panel.controller.as_deref(), Some("ILI9486"));
        assert_eq!(panel.touch_chip.as_deref(), Some("ADS7846"));
        assert_eq!(panel.resolution.as_deref(), Some("480x320"));
        assert_eq!(w.gpio_buttons[0].pin, 5);
    }

    #[test]
    fn an_unpublished_board_wires_nothing() {
        let board = Board::read(Path::new("/nonexistent/board.json"));
        assert!(board.identity.is_none() && board.displays.is_empty() && board.buttons.is_empty());
    }
}
