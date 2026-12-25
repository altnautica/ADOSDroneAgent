//! The regulatory posture a radio end runs under, as both writers of the
//! `wfb-stats` sidecar report it (`reg_posture`) and the status radio block
//! forwards it.

use serde::{Deserialize, Serialize};

/// Whether the operator pinned an operating region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "RadioRegMode"))]
#[serde(rename_all = "snake_case")]
pub enum RegMode {
    // No region is pinned: the radio transmits on the home channel and the
    // operator owns local compliance.
    Unrestricted,
    // The pinned region's domain is set on the radio.
    Region,
}

/// The posture both ends resolve from the same config, field for field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "RadioRegPosture"))]
pub struct RegPosture {
    pub mode: RegMode,
    /// The pinned ISO 3166-1 alpha-2 country, null under `unrestricted`.
    pub domain: Option<String>,
    /// Whether a domain that does not verify keeps the radio off the air.
    pub strict: bool,
}

impl RegPosture {
    /// The posture for a pinned `domain`; an empty one is `unrestricted`.
    pub fn new(domain: &str, strict: bool) -> Self {
        let pinned = !domain.is_empty();
        RegPosture {
            mode: if pinned {
                RegMode::Region
            } else {
                RegMode::Unrestricted
            },
            domain: pinned.then(|| domain.to_string()),
            strict: pinned && strict,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_pinned_domain_is_the_region_posture_and_none_is_unrestricted() {
        assert_eq!(
            serde_json::to_value(RegPosture::new("DE", true)).unwrap(),
            json!({"mode": "region", "domain": "DE", "strict": true})
        );
        // Without a pinned region nothing gates the radio, whatever the knob.
        assert_eq!(
            serde_json::to_value(RegPosture::new("", true)).unwrap(),
            json!({"mode": "unrestricted", "domain": null, "strict": false})
        );
    }
}
