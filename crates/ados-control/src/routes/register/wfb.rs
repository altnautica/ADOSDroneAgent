//! The node's own WFB radio link: status, history, pairing and the writes.

use crate::front::FrontState;
use crate::routes::{
    radio_adapter_role, radio_adapters, wfb, wfb_local_bind, wfb_move, wfb_pair_write, wfb_write,
};
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    // Link status, link-quality history and pair state.
    r.get_typed("/api/wfb", wfb::get_wfb_status)
        .get_typed("/api/wfb/history", wfb::get_wfb_history)
        .get_typed("/api/wfb/pair", wfb::get_wfb_pair_status)
        // The operator local-radio bind (through the supervisor socket) and the
        // unpair.
        .get_typed("/api/wfb/pair/local-bind", wfb_local_bind::get_local_bind)
        .post_typed("/api/wfb/pair/local-bind", wfb_local_bind::post_local_bind)
        .post_typed(
            "/api/wfb/pair/local-bind/cancel",
            wfb_local_bind::post_cancel_local_bind,
        )
        .post_typed("/api/wfb/pair/unpair", wfb_local_bind::post_unpair)
        // The coordinated channel hop and the runtime TX power (set + persist).
        .post_typed("/api/wfb/channel", wfb_write::set_wfb_channel)
        // The ground station's request to go to another of its radio channels.
        .post_typed(
            ados_protocol::radio_groups::DRONE_MOVE_PATH,
            wfb_move::post_wfb_move,
        )
        .put_typed("/api/wfb/tx-power", wfb_write::set_wfb_tx_power)
        // The auto-pair arm flag (a surgical config merge; a re-arm on a paired
        // rig is refused without a persist).
        .put_typed("/api/wfb/pair/auto-pair", wfb_pair_write::put_auto_pair)
        // Every WFB adapter with its role, per-adapter receive counters and
        // the receive-diversity block.
        .get_typed("/api/v1/radio/adapters", radio_adapters::get_radio_adapters)
        // The operator's role for one adapter (applied when the radio
        // services next start).
        .put_typed(
            "/api/v1/radio/adapters/role",
            radio_adapter_role::put_adapter_role,
        )
}
