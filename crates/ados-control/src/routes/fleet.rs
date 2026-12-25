//! Fleet enrollment route.
//!
//! Fleet awareness is opt-in: until the device enrolls in a fleet,
//! `/api/fleet/enrollment` reports `enrolled: false`. The body is static on
//! this surface, with no seam to read.

use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;

/// `GET /api/fleet/enrollment`: whether this device is enrolled in a fleet.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FleetEnrollment {
    pub enrolled: bool,
}

/// `GET /api/fleet/enrollment` → `{"enrolled": false}`. Fleet enrollment is off
/// on this device, so the body is the fixed not-enrolled object
/// `{"enrolled": false}`.
pub async fn get_enrollment() -> Json<FleetEnrollment> {
    Json(FleetEnrollment { enrolled: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The enrollment body is exactly `{"enrolled": false}`.
    #[tokio::test]
    async fn enrollment_is_the_not_enrolled_object() {
        let body = serde_json::to_value(get_enrollment().await.0).unwrap();
        assert_eq!(body, json!({ "enrolled": false }));
    }
}
