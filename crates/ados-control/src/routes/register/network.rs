//! Profile-agnostic network routes: the Wi-Fi client station and MAC pinning.

use crate::front::FrontState;
use crate::routes::{mac_adapters, mac_pin, network_client_read};
use ados_control_core::network_write;
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // The saved-profile listing (read-only nmcli) and the nearby-network scan.
    r.get_typed(
        "/api/v1/network/client/configured",
        network_client_read::get_client_configured,
    )
    .get_typed(
        "/api/v1/network/client/scan",
        network_client_read::get_client_scan,
    )
    // The station status and writes go through the Wi-Fi command socket on
    // every profile: a ground station's uplink daemon serves it, any other node
    // serves it from this process.
    .get_typed(
        "/api/v1/network/client/status",
        network_client_read::get_client_status,
    )
    .put_typed(
        "/api/v1/network/client/join",
        network_write::put_client_join,
    )
    .delete_typed("/api/v1/network/client", network_write::delete_client)
    .delete_typed(
        "/api/v1/network/client/configured/{name}",
        network_write::delete_client_configured,
    )
    .put_typed(
        "/api/v1/network/client/configured/{name}/autoconnect",
        network_write::put_client_autoconnect,
    )
    // MAC pinning: the per-adapter verdicts, and the pin (POST) and clear
    // (DELETE) that merge the mac_pin config the supervisor reconciler reads.
    .get_typed(
        "/api/v1/network/mac/adapters",
        mac_adapters::get_mac_adapters,
    )
    .post_typed("/api/v1/network/mac/pin", mac_pin::post_mac_pin)
    .delete_typed("/api/v1/network/mac/{iface}", mac_pin::delete_mac_pin)
}
