//! Onboarding, the settings batch, the local panel and the peripherals.

use crate::front::FrontState;
use crate::routes::lcd;
use crate::routes::peripherals::{registered, scan};
use crate::routes::setup::{apply, cloudflare, display, hardware, power, profile, status, wizard};
use ados_control_core::routes::table::Routes;

pub(super) fn register(r: Routes<FrontState>) -> Routes<FrontState> {
    let r = setup(r);
    let r = panel(r);
    peripherals(r)
}

fn setup(r: Routes<FrontState>) -> Routes<FrontState> {
    // The edge decides these on the setup lane: open while the node is
    // unpaired, the key once it is paired, and a setup token where the node
    // asks for one.
    r.get_typed("/api/v1/setup/status", status::get)
        .post_typed("/api/v1/setup/finish", wizard::finish)
        .post_typed("/api/v1/setup/skip", wizard::skip)
        .post_typed("/api/v1/setup/reset", wizard::reset)
        .post_typed("/api/v1/setup/step/{step_id}/skip", wizard::skip_step)
        .get_typed("/api/v1/setup/nudges", wizard::nudges)
        .post_typed("/api/v1/setup/nudges/{nudge_id}/ack", wizard::ack_nudge)
        .post_typed("/api/v1/setup/profile", profile::configure)
        .post_typed("/api/v1/setup/profile/redetect", profile::redetect)
        .get_typed("/api/v1/setup/hardware-check", hardware::get)
        .post_typed("/api/v1/setup/hardware-check/refresh", hardware::refresh)
        .get_typed("/api/v1/setup/display/options", display::get_options)
        .post_typed("/api/v1/setup/display/install", display::post_install)
        .get_typed("/api/v1/setup/display/job/{job_id}", display::get_job)
        .post_typed("/api/v1/setup/display/calibrate/start", display::calibrate)
        .post_typed(
            "/api/v1/setup/remote-access/cloudflare",
            cloudflare::install,
        )
        .get_typed("/api/v1/setup/cloudflare/verify", cloudflare::verify)
        .ws("/api/v1/setup/cloudflare/logs", cloudflare::journal::logs)
        .post_typed("/api/v1/setup/apply", apply::apply)
        .post_typed("/api/v1/setup/reboot", power::reboot)
        .post_typed("/api/v1/setup/shutdown", power::shutdown)
}

fn panel(r: Routes<FrontState>) -> Routes<FrontState> {
    r.get("/api/v1/display/snapshot", lcd::snapshot)
        .get_typed("/api/v1/display/page", lcd::page)
        .post_typed("/api/v1/display/page", lcd::open_page)
        .post_typed("/api/v1/display/calibrate/start", lcd::start_calibration)
        .get_typed("/api/v1/display/calibrate/status", lcd::calibration_status)
}

fn peripherals(r: Routes<FrontState>) -> Routes<FrontState> {
    // The hardware scan, and the registered peripherals with their actions.
    r.get_typed("/api/peripherals", scan::list_peripherals)
        .post_typed("/api/peripherals/scan", scan::scan_peripherals)
        .get_typed("/api/v1/peripherals", registered::list)
        .get_typed("/api/v1/peripherals/{peripheral_id}", registered::get)
        .post_typed(
            "/api/v1/peripherals/{peripheral_id}/config",
            registered::configure,
        )
        .post_typed(
            "/api/v1/peripherals/{peripheral_id}/action",
            registered::act,
        )
}
