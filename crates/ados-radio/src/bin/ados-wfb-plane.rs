//! `ados-wfb-plane` — one data plane over the radio driver daemon, run where
//! the agent supervises planes as processes. Takes the `wfb_rx` / `wfb_tx`
//! options with radio driver adapters (USB paths) in place of interfaces:
//!
//! ```text
//! ados-wfb-plane rx -p <port> -i <link_id> -c <host> -u <udp out> -K <key> [-l <ms>] <adapter>...
//! ados-wfb-plane tx -p <port> -i <link_id> -u <udp in> -K <key> [-k K -n N -T ms -B MHz -M mcs -S 0|1 -L 0|1 -G long|short] <adapter>
//! ados-wfb-plane bind drone_bind|gs_bind
//! ```

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ados-wfb-plane: runtime: {e}");
            return std::process::ExitCode::from(2);
        }
    };
    match rt.block_on(ados_radio::backend::userspace::plane_proc::run(&args)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ados-wfb-plane: {e}");
            std::process::ExitCode::from(1)
        }
    }
}
