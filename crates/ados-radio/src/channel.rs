//! WFB channel scanning + quietest-channel selection.
//!
//! Parse `iw <iface> scan`, count nearby
//! APs per standard 5 GHz WFB channel, and pick the least-congested one inside
//! the configured band. Used by the hop supervisor to choose a hop target.
//!
//! A monitor-mode interface often rejects `iw scan`; on any failure we fall
//! back to "all channels, zero interference", and the caller
//! then rotates rather than blindly staying put.

use std::collections::BTreeSet;
use std::future::Future;

/// Standard 5 GHz WFB channels: (channel number, centre freq MHz). 20 MHz BW.
///
/// Projected from `ados_protocol::wfb_status::STANDARD_CHANNELS`, the one table.
/// Three copies of these nine pairs used to ship, and the narrowest of them
/// omitted 40 and 44 — so a link on either rendered a null frequency on one
/// surface while its neighbour reported the right one.
pub fn standard_channels() -> Vec<(u8, u32)> {
    ados_protocol::wfb_status::STANDARD_CHANNELS
        .iter()
        .map(|c| (c.channel_number as u8, c.frequency_mhz as u32))
        .collect()
}

const BANDWIDTH_MHZ: u32 = 20;

/// Channels per band whitelist (case-insensitive, tolerates the dotted form).
fn band_channels(band: &str) -> Vec<u8> {
    let b = band.to_lowercase();
    if b.contains("u-nii-1") || b.contains("unii-1") {
        vec![36, 40, 44, 48]
    } else if b.contains("u-nii-3") || b.contains("unii-3") {
        vec![149, 153, 157, 161, 165]
    } else {
        standard_channels().iter().map(|(c, _)| *c).collect()
    }
}

/// Parse `iw scan` stdout into `(freq_mhz, signal_dbm)` pairs. Matches each
/// `freq: <n>` with the next `signal: <n>`.
pub fn parse_scan_results(output: &str) -> Vec<(u32, i32)> {
    let mut out = Vec::new();
    let mut cur_freq: u32 = 0;
    for line in output.lines() {
        let s = line.trim();
        if let Some(rest) = s.strip_prefix("freq:") {
            cur_freq = rest
                .split_whitespace()
                .next()
                .and_then(|t| t.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = s.strip_prefix("signal:") {
            if cur_freq > 0 {
                // "signal: -45.00 dBm" → -45
                let sig = rest
                    .trim()
                    .split('.')
                    .next()
                    .and_then(|t| t.trim().parse::<i32>().ok())
                    .unwrap_or(0);
                out.push((cur_freq, sig));
                cur_freq = 0;
            }
        }
    }
    out
}

/// Count detected APs falling within 20 MHz of each standard channel, returning
/// `(channel, ap_count)` sorted ascending by congestion (least busy first).
pub fn rank_channels(detected: &[(u32, i32)]) -> Vec<(u8, u32)> {
    let mut ranked: Vec<(u8, u32)> = standard_channels()
        .iter()
        .map(|&(ch, freq)| {
            let count = detected
                .iter()
                .filter(|&&(f, _)| (f as i64 - freq as i64).unsigned_abs() <= BANDWIDTH_MHZ as u64)
                .count() as u32;
            (ch, count)
        })
        .collect();
    ranked.sort_by_key(|&(_, count)| count);
    ranked
}

/// Ceiling on one `iw scan`. A scan dwells on every channel, so it gets longer
/// than the per-command adapter bound; a driver that never finishes it must
/// still hand the hop loop back.
const SCAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Every standard channel at zero interference: the flat ranking a failed or
/// unavailable scan leaves the caller.
pub fn unranked_channels() -> Vec<(u8, u32)> {
    standard_channels().iter().map(|&(c, _)| (c, 0)).collect()
}

/// Run `iw <iface> scan` and rank the standard channels. On any failure (e.g.
/// monitor mode rejects the scan, `iw` missing, timeout) returns every channel
/// at zero interference — the caller decides what to do with a flat ranking.
pub async fn scan_channels(iface: &str) -> Vec<(u8, u32)> {
    match ados_proc::run::run("iw", &[iface, "scan"], &[], SCAN_TIMEOUT).await {
        ados_proc::RunOutcome::Exited {
            code: Some(0),
            stdout,
            ..
        } => rank_channels(&parse_scan_results(&stdout)),
        ados_proc::RunOutcome::TimedOut => {
            tracing::warn!(iface, "iw_scan_timeout");
            unranked_channels()
        }
        _ => unranked_channels(),
    }
}

/// Apply the regulatory `enabled` filter to the in-band candidate list.
///
/// The drone and ground frequently run different regulatory domains, so a hop to
/// a channel the local adapter forbids fails `iw set channel` with -22 and
/// splits the pair onto divergent frequencies. The filter is only applied when
/// `enabled` is `Some` and non-empty (an empty / unknown set means "could not
/// determine" → do not restrict). Unlike the ground-side sweep, which sweeps the
/// unfiltered list rather than refuse, the drone hop target returns an EMPTY
/// candidate list when the band ∩ enabled intersection is empty: the caller then
/// stays put (no hop) rather than announce a channel the link cannot share.
fn apply_enabled_filter(allowed: Vec<u8>, enabled: Option<&BTreeSet<u8>>) -> Vec<u8> {
    if let Some(enabled) = enabled {
        if !enabled.is_empty() {
            return allowed
                .into_iter()
                .filter(|c| enabled.contains(c))
                .collect();
        }
    }
    allowed
}

/// Pick a hop target: the quietest in-band, regulatory-enabled channel that is
/// not `current`. Runs `scan` (the radio's live ranking) only when a candidate
/// exists. Equally quiet channels are taken in turn, so repeated hops walk the
/// band instead of bouncing between two channels.
///
/// `enabled` is the set of channels the local adapter's regulatory domain
/// permits. When it is `Some` and non-empty the candidate set is intersected
/// with it; if that intersection is empty the function returns `current` (no
/// hop), so the drone never announces a channel the pair cannot share. Returns
/// `current` when no other candidate exists.
pub async fn pick_hop_target<F>(
    scan: F,
    current: u8,
    band: &str,
    enabled: Option<&BTreeSet<u8>>,
) -> u8
where
    F: Future<Output = Vec<(u8, u32)>>,
{
    let allowed = apply_enabled_filter(band_channels(band), enabled);
    // No regulatory-enabled in-band channel → stay put (no hop).
    if allowed.is_empty() {
        return current;
    }
    let ranked = scan.await;
    pick_from_ranking(&ranked, current, band, enabled)
}

/// The choice [`pick_hop_target`] makes from one scan's `ranked` list
/// (`(channel, ap_count)`): the quietest enabled in-band channel that is not
/// `current`, the first one above `current` (wrapping round the band) among
/// equals. A channel the scan did not report ranks last. `current` when there
/// is no other candidate.
pub fn pick_from_ranking(
    ranked: &[(u8, u32)],
    current: u8,
    band: &str,
    enabled: Option<&BTreeSet<u8>>,
) -> u8 {
    let mut in_turn = band_channels(band);
    let after = in_turn
        .iter()
        .position(|&c| c == current)
        .map_or(0, |i| i + 1);
    in_turn.rotate_left(after);
    let count = |ch: u8| {
        ranked
            .iter()
            .find(|&&(c, _)| c == ch)
            .map_or(u32::MAX, |&(_, n)| n)
    };
    // `min_by_key` keeps the first of equals: the next one in turn.
    apply_enabled_filter(in_turn, enabled)
        .into_iter()
        .filter(|&c| c != current)
        .min_by_key(|&c| count(c))
        .unwrap_or(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scan_pairs_freq_with_signal() {
        let out = "BSS aa:bb\n\tfreq: 5745\n\tsignal: -45.00 dBm\nBSS cc:dd\n\tfreq: 5180\n\tsignal: -70.00 dBm\n";
        let got = parse_scan_results(out);
        assert_eq!(got, vec![(5745, -45), (5180, -70)]);
    }

    #[test]
    fn rank_counts_aps_within_band_and_sorts() {
        // Two APs near 5745 (ch149), one near 5180 (ch36).
        let detected = vec![(5745, -40), (5750, -50), (5180, -60)];
        let ranked = rank_channels(&detected);
        // Least congested first; channels with 0 APs sort ahead of busy ones.
        assert_eq!(ranked[0].1, 0); // some empty channel leads
                                    // ch149 should show 2, ch36 should show 1.
        let c149 = ranked.iter().find(|(c, _)| *c == 149).unwrap().1;
        let c36 = ranked.iter().find(|(c, _)| *c == 36).unwrap().1;
        assert_eq!(c149, 2);
        assert_eq!(c36, 1);
    }

    #[test]
    fn band_filter_unii3_only_5ghz_high() {
        assert_eq!(band_channels("u-nii-3"), vec![149, 153, 157, 161, 165]);
        assert_eq!(band_channels("unii-1"), vec![36, 40, 44, 48]);
        assert_eq!(band_channels("all").len(), 9);
    }

    #[test]
    fn a_flat_ranking_walks_the_whole_band() {
        let flat: Vec<(u8, u32)> = band_channels("u-nii-3")
            .into_iter()
            .map(|c| (c, 0))
            .collect();
        let mut current = 149;
        for next in [153, 157, 161, 165, 149] {
            current = pick_from_ranking(&flat, current, "u-nii-3", None);
            assert_eq!(current, next);
        }
        // A scan that reported nothing is as flat.
        assert_eq!(pick_from_ranking(&[], 161, "u-nii-3", None), 165);
    }

    #[test]
    fn a_quieter_channel_wins_over_the_next_in_turn() {
        let ranked = [(161, 0), (153, 1), (157, 2), (149, 3), (165, 3)];
        assert_eq!(pick_from_ranking(&ranked, 149, "u-nii-3", None), 161);
        // Not permitted here: the next quietest.
        let enabled: BTreeSet<u8> = [149, 153, 157].into_iter().collect();
        assert_eq!(
            pick_from_ranking(&ranked, 149, "u-nii-3", Some(&enabled)),
            153
        );
    }

    #[test]
    fn empty_scan_keeps_all_channels_zero() {
        let ranked = rank_channels(&[]);
        assert_eq!(ranked.len(), 9);
        assert!(ranked.iter().all(|(_, c)| *c == 0));
    }

    #[test]
    fn enabled_filter_intersects_band_with_regulatory_set() {
        // u-nii-3 band ∩ {149, 153} → only those two candidates remain.
        let enabled: BTreeSet<u8> = [149, 153].into_iter().collect();
        let got = apply_enabled_filter(band_channels("u-nii-3"), Some(&enabled));
        assert_eq!(got, vec![149, 153]);
    }

    #[test]
    fn enabled_filter_empty_intersection_yields_no_candidates() {
        // The adapter only permits channels outside the band → empty list → the
        // caller stays put (no hop). This is the divergent-domain deadlock guard.
        let enabled: BTreeSet<u8> = [36, 40].into_iter().collect();
        let got = apply_enabled_filter(band_channels("u-nii-3"), Some(&enabled));
        assert!(got.is_empty());
    }

    #[test]
    fn enabled_filter_unknown_set_does_not_restrict() {
        // None → unfiltered (full u-nii-3 set).
        let got = apply_enabled_filter(band_channels("u-nii-3"), None);
        assert_eq!(got, vec![149, 153, 157, 161, 165]);
        // An empty set is treated as "could not determine" → unfiltered.
        let empty: BTreeSet<u8> = BTreeSet::new();
        let got = apply_enabled_filter(band_channels("u-nii-3"), Some(&empty));
        assert_eq!(got, vec![149, 153, 157, 161, 165]);
    }

    #[tokio::test]
    async fn pick_hop_target_empty_intersection_returns_current_no_hop() {
        // band u-nii-3 but the adapter only enables u-nii-1 → no candidate →
        // pick_hop_target returns `current` (no hop). No scan is reached because
        // the candidate list is empty before the scan.
        let enabled: BTreeSet<u8> = [36, 40, 44, 48].into_iter().collect();
        let scan = async { unreachable!("no candidate, so no scan") };
        let got = pick_hop_target(scan, 149, "u-nii-3", Some(&enabled)).await;
        assert_eq!(got, 149);
    }
}
