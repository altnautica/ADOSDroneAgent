//! How a ground station shares its hotspots' airtime between its drones
//! (`fleet.policy`).

use std::path::Path;

use serde::{Deserialize, Serialize};

/// What every drone streams while nobody is focused on it. Full quality is not
/// a choice here: that is what focus gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GridTier {
    Thumb,
    Low,
    #[default]
    Grid,
}

/// The rules the ground station's video quality controller follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetPolicy {
    pub grid_tier: GridTier,
    /// The most drones in focus at once; one more takes the place of the drone
    /// focused longest.
    pub max_focus: u8,
    /// A hotspot channel busier than this, in percent, lowers the drones on it.
    pub busy_high_pct: u8,
    /// A hotspot channel quieter than this, in percent, raises them again.
    /// Always below [`busy_high_pct`](Self::busy_high_pct).
    pub busy_low_pct: u8,
}

impl Default for FleetPolicy {
    fn default() -> Self {
        Self {
            grid_tier: GridTier::Grid,
            max_focus: 4,
            busy_high_pct: 70,
            busy_low_pct: 50,
        }
    }
}

impl FleetPolicy {
    /// The rules the schema's per-field bounds cannot hold the native reader
    /// to: a hand-edited file reaches this process unvalidated.
    fn checked(self) -> Result<Self, String> {
        if self.max_focus == 0 {
            return Err("fleet.policy.max_focus must be at least 1".into());
        }
        if self.busy_low_pct >= self.busy_high_pct {
            return Err(
                "fleet.policy.busy_low_pct must be less than fleet.policy.busy_high_pct".into(),
            );
        }
        Ok(self)
    }
}

/// The policy in the config file at `path`, or why it cannot be used.
pub fn fleet_policy_from(path: &Path) -> Result<FleetPolicy, String> {
    crate::schema::load_slice::<FleetPolicy>(path, "/fleet/policy")?.checked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<FleetPolicy, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, text).unwrap();
        fleet_policy_from(&path)
    }

    #[test]
    fn the_native_defaults_are_the_schemas() {
        crate::schema::assert_slice_conforms::<FleetPolicy>("/fleet/policy");
        assert_eq!(read(""), Ok(FleetPolicy::default()));
    }

    #[test]
    fn a_partial_block_keeps_the_other_defaults() {
        let policy = read("fleet:\n  policy:\n    grid_tier: low\n    max_focus: 2\n").unwrap();
        assert_eq!((policy.grid_tier, policy.max_focus), (GridTier::Low, 2));
        assert_eq!(policy.busy_high_pct, 70);
    }

    #[test]
    fn a_policy_that_could_not_settle_is_an_error() {
        for bad in ["busy_low_pct: 70", "max_focus: 0", "grid_tier: main"] {
            let text = format!("fleet:\n  policy:\n    {bad}\n");
            assert!(read(&text).is_err(), "{bad}");
        }
    }
}
