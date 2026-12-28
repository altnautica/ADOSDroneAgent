//! Which channels a hotspot may use, and what a wide channel spans.

use ados_protocol::netif::phy::Band;

/// The 5 GHz blocks that are not shared with radar and take a wide channel.
const BLOCKS: [[u16; 4]; 2] = [[36, 40, 44, 48], [149, 153, 157, 161]];

/// The last 5 GHz channel, which has no neighbour to widen onto.
const LAST_5GHZ: u16 = 165;

/// Whether `channel` is in the 2.4 GHz band.
pub(super) fn is_2ghz(channel: u16) -> bool {
    (1..=13).contains(&channel)
}

/// Whether a hotspot may use `channel`, or why not.
pub(super) fn check(channel: u16) -> Result<(), String> {
    if is_2ghz(channel) || channel == LAST_5GHZ || BLOCKS.iter().any(|b| b.contains(&channel)) {
        return Ok(());
    }
    let why = match channel {
        52..=144 => "is shared with radar",
        // Channel numbers above 5 GHz, and a frequency given instead of one.
        181..=233 | 5925..=7125 => "is in the 6 GHz band, which is not allowed here",
        _ => "is not a hotspot channel",
    };
    Err(format!(
        "Channel {channel} {why}. Use 1 to 13, 36 to 48, or 149 to 165."
    ))
}

/// The first and last 20 MHz channel a `width`-wide network on `channel`
/// occupies; `None` when it cannot be that wide there.
pub(super) fn span(channel: u16, width: u16) -> Option<(u16, u16)> {
    if width == 20 {
        return Some((channel, channel));
    }
    let block = BLOCKS.iter().find(|b| b.contains(&channel))?;
    let count = usize::from(width / 20);
    let at = block.iter().position(|c| *c == channel)?;
    let first = at / count * count;
    Some((block[first], *block.get(first + count - 1)?))
}

/// The centre channel of a `width`-wide network on `channel`.
pub(super) fn centre(channel: u16, width: u16) -> Option<u16> {
    span(channel, width).map(|(first, last)| (first + last) / 2)
}

/// Whether the second half of a 40 MHz channel lies above `channel`.
pub(super) fn widens_up(channel: u16) -> bool {
    span(channel, 40).is_some_and(|(first, _)| first == channel)
}

/// The widest network, up to `want`, `band` can start on `channel`: every
/// 20 MHz piece has to be usable. `None` when the channel itself is not. A
/// 2.4 GHz network is always 20 MHz; the band has no room for more.
pub(super) fn fit_width(channel: u16, want: u16, band: &Band) -> Option<u16> {
    const HT40: u16 = 0x2;
    [80, 40, 20]
        .into_iter()
        .filter(|width| *width == 20 || (*width <= want && !is_2ghz(channel)))
        .filter(|width| match width {
            80 => band.vht.is_some(),
            40 => band.ht.is_some_and(|ht| ht & HT40 != 0),
            _ => true,
        })
        .find(|width| {
            span(channel, *width)
                .is_some_and(|(first, last)| (first..=last).step_by(4).all(|c| band.usable(c)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_channels_without_radar_and_below_6ghz_are_accepted() {
        for ok in (1..=13).chain([36, 40, 44, 48, 149, 153, 157, 161, 165]) {
            assert_eq!(check(ok), Ok(()), "{ok}");
        }
        for (bad, says) in [
            (0, "not a hotspot channel"),
            (14, "not a hotspot channel"),
            (38, "not a hotspot channel"),
            (52, "radar"),
            (100, "radar"),
            (144, "radar"),
            (177, "not a hotspot channel"),
            (189, "6 GHz"),
            (5955, "6 GHz"),
        ] {
            let why = check(bad).unwrap_err();
            assert!(why.contains(says), "{bad}: {why}");
            assert!(why.contains("149 to 165"), "it says what to use: {why}");
        }
    }

    #[test]
    fn the_centre_follows_the_width() {
        for (channel, width, want) in [
            (36, 20, Some(36)),
            (36, 40, Some(38)),
            (40, 40, Some(38)),
            (44, 40, Some(46)),
            (48, 80, Some(42)),
            (149, 80, Some(155)),
            (157, 40, Some(159)),
            (161, 80, Some(155)),
            (165, 20, Some(165)),
            (165, 40, None),
            (6, 20, Some(6)),
            (6, 40, None),
        ] {
            assert_eq!(centre(channel, width), want, "{channel}@{width}");
        }
        assert!(widens_up(36) && !widens_up(40) && widens_up(157) && !widens_up(161));
    }
}
