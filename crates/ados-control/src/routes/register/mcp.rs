//! MCP-token management for the AI-control surface.

use crate::front::FrontState;
use crate::routes::mcp;
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // status is a read; mint issues a credential (authorized in the handler to
    // on-box or a valid key); revoke needs the admin scope class. The edge
    // honours a minted token only when `mcp.token_accept_enabled` is set.
    r.get_typed("/api/mcp/status", mcp::get_mcp_status)
        .post_typed("/api/mcp/tokens", mcp::mint_mcp_token)
        .post_typed("/api/mcp/revoke", mcp::revoke_mcp_token)
}
