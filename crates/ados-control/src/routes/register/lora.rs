//! The LoRa beacon lane: state, the compiled region table, beacons heard and
//! the region / channel / power write.

use crate::front::FrontState;
use crate::routes::lora;
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    r.get_typed("/api/v1/lora", lora::get_lora)
        .put_typed("/api/v1/lora", lora::put_lora)
        .get_typed("/api/v1/lora/regions", lora::get_lora_regions)
        .get_typed("/api/v1/lora/beacons", lora::get_lora_beacons)
}
