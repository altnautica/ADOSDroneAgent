//! The PIC arbiter, gamepad and Bluetooth writes. They reach the ados-pic and
//! ados-input daemons over sockets that exist only when hid-rust is enabled, so
//! they are registered (and native) only then. All of them are ground-station
//! routes behind the shared profile gate.

use crate::routes::{gs_bluetooth, gs_gamepad_write, gs_input_native, gs_pic};
use ados_control_core::routes::gate;
use ados_control_core::routes::table::Routes;
use ados_control_core::state::AppState;
use axum::extract::FromRef;

pub fn register<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
{
    let gate = axum::middleware::from_fn(gate::require_ground_station);
    r.scoped(gate, ground_station)
}

/// Every write here is ground-station only, behind the one profile gate.
fn ground_station<S>(r: Routes<S>) -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    AppState: FromRef<S>,
{
    r.post_typed("/api/v1/ground-station/pic/claim", gs_pic::post_pic_claim)
        .post_typed(
            "/api/v1/ground-station/pic/release",
            gs_pic::post_pic_release,
        )
        .post_typed(
            "/api/v1/ground-station/pic/confirm-token",
            gs_pic::post_pic_confirm_token,
        )
        .post_typed(
            "/api/v1/ground-station/pic/heartbeat",
            gs_pic::post_pic_heartbeat,
        )
        .put_typed(
            "/api/v1/ground-station/gamepads/primary",
            gs_gamepad_write::put_gamepad_primary,
        )
        // The bindings document is `ados_hid`'s `ControlsDoc`, which carries no
        // schema, so this write records no body type.
        .put(
            "/api/v1/ground-station/input/bindings",
            gs_input_native::put_bindings,
        )
        // `RcSettings` carries no schema either.
        .put("/api/v1/ground-station/input/rc", gs_input_native::put_rc)
        .post_typed(
            "/api/v1/ground-station/bluetooth/scan",
            gs_bluetooth::post_bluetooth_scan,
        )
        .post_typed(
            "/api/v1/ground-station/bluetooth/pair",
            gs_bluetooth::post_bluetooth_pair,
        )
        .delete_typed(
            "/api/v1/ground-station/bluetooth/{mac}",
            gs_bluetooth::delete_bluetooth,
        )
}
