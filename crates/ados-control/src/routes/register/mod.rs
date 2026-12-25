//! Route registration, one file per domain. Each `register` adds its routes to
//! the shared [`Routes`] builder, which records every one in the native table.

mod config;
mod logs;
mod lora;
mod mcp;
mod network;
mod pairing;
mod remote_access;
mod security;
mod sensing;
mod setup;
mod system;
mod video;
mod wfb;

use ados_control_core::routes::table::Routes;

use crate::front::FrontState;

/// Every native route. The HID writes reach daemons whose sockets exist only
/// when hid-rust is enabled, so they are registered only then.
pub(super) fn register_all(r: Routes<FrontState>, hid_native: bool) -> Routes<FrontState> {
    let r = system::register(r);
    let r = config::register(r);
    let r = pairing::register(r);
    let r = ados_control_plugins::register::register(r);
    let r = video::register(r);
    let r = wfb::register(r);
    let r = ados_control_gs::register::ground_station::register(r);
    let r = network::register(r);
    let r = mcp::register(r);
    let r = logs::register(r);
    let r = sensing::register(r);
    let r = lora::register(r);
    let r = ados_control_flight::register::register(r);
    let r = security::register(r);
    let r = remote_access::register(r);
    let r = setup::register(r);
    if hid_native {
        ados_control_gs::register::hid::register(r)
    } else {
        r
    }
}
