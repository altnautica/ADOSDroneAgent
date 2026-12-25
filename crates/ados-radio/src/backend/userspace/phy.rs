//! Channel widths on the userspace radio: which secondary channel a 40 MHz
//! channel pairs with, the width a channel can actually land at, and the
//! firmware image a width needs.

use ados_radio_wire::{FwKind, SecOffset};

/// The secondary-channel offset for `number` at `width_mhz`; `None` when the
/// channel has no partner at that width (165 at 40 MHz) or the width is not
/// one this backend tunes.
pub fn sec_offset(number: u8, width_mhz: u8) -> Option<SecOffset> {
    match width_mhz {
        5 | 10 | 20 => Some(SecOffset::None),
        40 => pair_40(number),
        _ => None,
    }
}

/// 40 MHz pairs: 2.4 GHz channels pair four up (1-7) or four down (8-13);
/// 5 GHz channels pair within the standard 40 MHz blocks (36/40 ... 157/161).
fn pair_40(number: u8) -> Option<SecOffset> {
    match number {
        1..=7 => Some(SecOffset::Above),
        8..=13 => Some(SecOffset::Below),
        36..=144 if (number - 36).is_multiple_of(4) => {
            Some(if ((number - 36) / 4).is_multiple_of(2) {
                SecOffset::Above
            } else {
                SecOffset::Below
            })
        }
        149..=161 if (number - 149).is_multiple_of(4) => {
            Some(if ((number - 149) / 4).is_multiple_of(2) {
                SecOffset::Above
            } else {
                SecOffset::Below
            })
        }
        _ => None,
    }
}

/// The width `number` lands at when `want_mhz` is asked for: `want_mhz`
/// where the channel supports it, else the 20 MHz baseline.
pub fn land_width(number: u8, want_mhz: u8) -> u8 {
    if sec_offset(number, want_mhz).is_some() {
        want_mhz
    } else {
        ados_link_model::hop::caps::BASELINE_WIDTH_MHZ
    }
}

/// Narrowband widths need the narrowband firmware image, loaded when the
/// adapter is opened (the chip's MAC timing is set for the width at init).
pub fn fw_for_width(width_mhz: u8) -> FwKind {
    if width_mhz <= 10 {
        FwKind::TenMhz
    } else {
        FwKind::Normal
    }
}

pub use ados_link_model::hop::caps::is_narrowband;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forty_megahertz_pairs_follow_the_standard_blocks() {
        assert_eq!(sec_offset(149, 40), Some(SecOffset::Above));
        assert_eq!(sec_offset(153, 40), Some(SecOffset::Below));
        assert_eq!(sec_offset(157, 40), Some(SecOffset::Above));
        assert_eq!(sec_offset(161, 40), Some(SecOffset::Below));
        assert_eq!(sec_offset(165, 40), None);
        assert_eq!(sec_offset(36, 40), Some(SecOffset::Above));
        assert_eq!(sec_offset(40, 40), Some(SecOffset::Below));
        assert_eq!(sec_offset(100, 40), Some(SecOffset::Above));
        assert_eq!(sec_offset(144, 40), Some(SecOffset::Below));
        assert_eq!(sec_offset(6, 40), Some(SecOffset::Above));
        assert_eq!(sec_offset(11, 40), Some(SecOffset::Below));
        assert_eq!(sec_offset(149, 80), None);
        assert_eq!(sec_offset(165, 20), Some(SecOffset::None));
    }

    #[test]
    fn a_channel_without_a_partner_lands_at_the_baseline() {
        assert_eq!(land_width(157, 40), 40);
        assert_eq!(land_width(165, 40), 20);
        assert_eq!(land_width(165, 10), 10);
    }

    #[test]
    fn narrowband_widths_take_the_narrowband_image() {
        assert_eq!(fw_for_width(5), FwKind::TenMhz);
        assert_eq!(fw_for_width(10), FwKind::TenMhz);
        assert_eq!(fw_for_width(20), FwKind::Normal);
        assert_eq!(fw_for_width(40), FwKind::Normal);
    }
}
