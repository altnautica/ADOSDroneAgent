//! The bitrate and FEC rungs the radio steps between and an operator can pin.

/// One rung of the bitrate / FEC ladder. `fec_k`/`fec_n` drive the `wfb_tx`
/// Reed-Solomon configuration; `bitrate_kbps` is applied to the video encoder as
/// a ceiling, so a degrading link emits FEWER on-air bytes rather than more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitrateTier {
    pub name: &'static str,
    pub bitrate_kbps: u32,
    pub fec_k: u8,
    pub fec_n: u8,
}

impl BitrateTier {
    /// The rung's Reed-Solomon `(k, n)`.
    pub fn fec(&self) -> (u8, u8) {
        (self.fec_k, self.fec_n)
    }

    /// The share of a block the rung can lose and still rebuild, percent.
    pub fn parity_percent(&self) -> f64 {
        f64::from(self.fec_n.saturating_sub(self.fec_k)) / f64::from(self.fec_n) * 100.0
    }
}

/// The default ladder. Rung 0 is the high-quality default the controller climbs
/// back to; the last rung is the rescue rung (200% FEC) for a very degraded
/// link.
pub const DEFAULT_TIERS: [BitrateTier; 4] = [
    BitrateTier {
        name: "high",
        bitrate_kbps: 4000,
        fec_k: 8,
        fec_n: 12,
    },
    BitrateTier {
        name: "medium",
        bitrate_kbps: 3000,
        fec_k: 8,
        fec_n: 14,
    },
    BitrateTier {
        name: "low",
        bitrate_kbps: 2000,
        fec_k: 8,
        fec_n: 16,
    },
    BitrateTier {
        name: "rescue",
        bitrate_kbps: 1200,
        fec_k: 4,
        fec_n: 12,
    },
];
