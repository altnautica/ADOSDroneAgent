//! `ados-kiosk`: the HDMI kiosk (`ados-kiosk.service`). The service body lives
//! in the library (`ados_display::kiosk::run`).

fn main() -> std::process::ExitCode {
    ados_service::logging::init("ados-kiosk");
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(error) => {
            eprintln!("Error: tokio runtime: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    runtime.block_on(ados_display::kiosk::run())
}
