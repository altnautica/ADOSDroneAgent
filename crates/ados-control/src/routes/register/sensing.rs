//! The sensing surface: the host clock, the rig sensor table and its rig
//! writes, capture storage, and GNSS (fix, RTK base, RTCM injection).

use crate::front::FrontState;
use crate::routes::sensing::{clock, gnss, rig_write, sensors, storage};
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    r.get_typed("/api/v1/clock", clock::get_clock)
        .get_typed("/api/v1/sensors", sensors::get_sensors)
        .put_typed("/api/v1/sensors/rig", rig_write::put_rig)
        .post_typed("/api/v1/sensors/rig/lidar", rig_write::post_rig_lidar)
        .get_typed("/api/v1/storage", storage::get_storage)
        .get_typed("/api/v1/gnss", gnss::get_gnss)
        .put_typed("/api/v1/gnss/base", gnss::put_base)
        .post_typed("/api/v1/gnss/rtcm", gnss::post_rtcm)
}
