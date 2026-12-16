//! Remote access: Tailscale state and actions, and the MAVLink WebSocket on
//! the front's own origin (the path a page served over the tailnet HTTPS
//! address uses).

use crate::front::FrontState;
use crate::routes::{mavlink_ws, remote_access};
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // The mutations change who can reach the node: refused over the radio
    // relay (`relay_forbidden`), and behind the paired key or a dashboard
    // session like every other native route.
    r.get_typed("/api/remote-access/tailscale", remote_access::get_tailscale)
        .post_typed(
            "/api/remote-access/tailscale/install",
            remote_access::post_install,
        )
        .post_typed(
            "/api/remote-access/tailscale/connect",
            remote_access::post_connect,
        )
        .post_typed(
            "/api/remote-access/tailscale/https",
            remote_access::post_https,
        )
        .post_typed(
            "/api/remote-access/tailscale/logout",
            remote_access::post_logout,
        )
        // Public at the edge: the router behind it demands its ticket.
        .ws("/api/mavlink/ws", mavlink_ws::proxy_mavlink_ws)
}
