//! Enabled and DFS channel sets from the host's global regulatory domain, for
//! a radio the kernel has no PHY for (the userspace driver). Same split as the
//! per-PHY sets: `enabled` holds channels usable without a channel
//! availability check, `dfs` those flagged DFS or no-IR.

use std::collections::BTreeSet;

/// `(enabled, dfs)` for the global domain `iw reg get` reports. Both empty
/// when it cannot be read ("could not determine").
pub async fn global_channel_sets() -> (BTreeSet<u8>, BTreeSet<u8>) {
    match super::run_cmd_output("iw", &["reg", "get"]).await {
        Ok(out) => parse_global_rules(&out, &crate::channel::standard_channels()),
        Err(()) => (BTreeSet::new(), BTreeSet::new()),
    }
}

/// Classify each `(channel, centre MHz)` against the rules of the `global`
/// block: a 20 MHz channel is covered when a rule's range holds both edges.
pub(crate) fn parse_global_rules(
    out: &str,
    channels: &[(u8, u32)],
) -> (BTreeSet<u8>, BTreeSet<u8>) {
    let mut rules = Vec::new();
    let mut in_global = false;
    for line in out.lines() {
        let t = line.trim();
        if t == "global" {
            in_global = true;
        } else if in_global && t.starts_with("phy#") {
            break;
        } else if in_global {
            rules.extend(parse_rule(t));
        }
    }
    let (mut enabled, mut dfs) = (BTreeSet::new(), BTreeSet::new());
    for &(ch, centre) in channels {
        let (lo, hi) = (centre.saturating_sub(10), centre + 10);
        if let Some(&(_, _, restricted)) = rules.iter().find(|r| r.0 <= lo && hi <= r.1) {
            if restricted {
                dfs.insert(ch);
            } else {
                enabled.insert(ch);
            }
        }
    }
    (enabled, dfs)
}

/// `(5250 - 5350 @ 80), (N/A, 24), (0 ms), DFS` → `(5250, 5350, true)`.
fn parse_rule(t: &str) -> Option<(u32, u32, bool)> {
    let range = t.strip_prefix('(')?.split(')').next()?;
    let (span, _width) = range.split_once('@')?;
    let (start, end) = span.split_once('-')?;
    let mhz = |s: &str| s.trim().parse::<f64>().ok().map(|v| v as u32);
    let restricted = t.contains("DFS") || t.contains("NO-IR");
    Some((mhz(start)?, mhz(end)?, restricted))
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: &str = "global\ncountry US: DFS-FCC\n\
        \t(2400 - 2472 @ 40), (N/A, 30), (N/A)\n\
        \t(5150 - 5250 @ 80), (N/A, 23), (N/A), AUTO-BW\n\
        \t(5250 - 5350 @ 80), (N/A, 24), (0 ms), DFS, AUTO-BW\n\
        \t(5730 - 5850 @ 80), (N/A, 30), (N/A), AUTO-BW\n\
        \nphy#1 (self-managed)\ncountry 00: DFS-UNSET\n\
        \t(5170 - 5850 @ 80), (N/A, 20), (N/A)\n";

    #[test]
    fn global_block_splits_enabled_from_dfs_and_ignores_phy_blocks() {
        let chans = [
            (1, 2412),
            (36, 5180),
            (52, 5260),
            (100, 5500),
            (149, 5745),
            (165, 5825),
        ];
        let (enabled, dfs) = parse_global_rules(US, &chans);
        assert_eq!(
            enabled.into_iter().collect::<Vec<_>>(),
            vec![1, 36, 149, 165]
        );
        assert_eq!(dfs.into_iter().collect::<Vec<_>>(), vec![52]);
    }

    #[test]
    fn unreadable_output_determines_nothing() {
        let (enabled, dfs) = parse_global_rules("command failed", &[(36, 5180)]);
        assert!(enabled.is_empty() && dfs.is_empty());
    }
}
