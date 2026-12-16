//! Node pairing and the dashboard-access PIN.

use crate::front::FrontState;
use crate::routes::{dashboard_pin, pairing};
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // The node-identity probe and the local pairing handshake. info and claim
    // are public (the auth-exempt set); unpair requires the key.
    r.get_typed("/api/pairing/info", pairing::get_pairing_info)
        .post_typed("/api/pairing/claim", pairing::claim_pairing)
        .post_typed("/api/pairing/unpair", pairing::unpair)
        // Dashboard-access PIN: the off-box browser gate. status, verify and
        // set are public at the edge (set authorizes in the handler); clear
        // stays behind the normal gate. A correct PIN mints a session the front
        // accepts as an alternative data-plane credential to X-ADOS-Key.
        .get_typed("/api/dashboard/pin/status", dashboard_pin::get_pin_status)
        .post_typed("/api/dashboard/pin/verify", dashboard_pin::verify_pin)
        .post_typed("/api/dashboard/pin/set", dashboard_pin::set_pin)
        .post_typed("/api/dashboard/pin/clear", dashboard_pin::clear_pin)
}
