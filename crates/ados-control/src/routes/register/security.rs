//! The operator API key: rotate and clear.

use crate::front::FrontState;
use crate::routes::security_api_key;
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // Both change who the node trusts: refused in the handler over the radio
    // relay and to a remote caller, and unmapped for MCP tokens.
    r.post_typed(
        "/api/v1/security/api-key/rotate",
        security_api_key::rotate_api_key,
    )
    .delete_typed("/api/v1/security/api-key", security_api_key::clear_api_key)
}
