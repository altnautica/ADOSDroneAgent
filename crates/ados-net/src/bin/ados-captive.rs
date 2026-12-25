//! `ados-captive`: the first-boot captive portal (`ados-setup-captive.service`).
//! The service body lives in the library (`ados_net::captive::run`).

fn main() -> std::process::ExitCode {
    ados_service::logging::init("ados-captive");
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
    runtime.block_on(ados_net::captive::run())
}
