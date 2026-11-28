//! The agent config surface: its JSON Schema and the effective values.

use crate::front::FrontState;
use crate::routes::{config_rw, config_schema};
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // The build-time-embedded shape of the config surface (types, enums,
    // defaults, secret markers), so a schema-driven settings UI renders without
    // hand-typed forms. Shape only; the values stay on /api/config.
    r.get_typed("/api/config/schema", config_schema::get_config_schema)
        // The effective values (secrets redacted) and the validated write.
        .get_typed("/api/config", config_rw::get_config)
        .put_typed("/api/config", config_rw::put_config)
}
