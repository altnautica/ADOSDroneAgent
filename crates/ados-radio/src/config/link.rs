//! Link presets read from `video.wfb`.

/// Operator-facing radio link presets, each mapping to the trio of wfb-ng
/// tunables `(mcs_index, fec_k, fec_n)`. Tuned for RTL8812EU radios on a 20 MHz
/// channel. Values are byte-identical to the Python `_LINK_PRESETS` table.
///
/// - `conservative` MCS 1, FEC 8/12 (50% redundancy). The default; robust under
///   low SNR / host-vbus power budgets / a noisy bench.
/// - `balanced` MCS 3, FEC 8/12 (50% redundancy). Headroom for outdoor links
///   where SNR is reliably above ~10 dB.
/// - `aggressive` MCS 5, FEC 8/10 (25% redundancy). Excellent SNR + close-in.
///
/// Returns `None` for an unknown preset name (caller keeps the current config).
pub fn link_preset_trio(preset: &str) -> Option<(u8, u8, u8)> {
    match preset {
        "conservative" => Some((1, 8, 12)),
        "balanced" => Some((3, 8, 12)),
        "aggressive" => Some((5, 8, 10)),
        _ => None,
    }
}
