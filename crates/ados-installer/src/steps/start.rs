//! Start: move every service onto the installed build ([`crate::cycle`]): stop
//! them all, start the supervisor (which brings up the profile's service set),
//! then kick the profile's start set. Required. Runs only after the units are
//! installed AND the binaries they exec are present.
//!
//! THE ORDERING INVARIANT lives in this step's `requires`: it depends on both
//! `systemd` (units deployed + enabled) AND `fetch_binaries` (the prebuilt
//! `ados-supervisor` binary on disk). The bash installer's bug was starting the
//! supervisor inside `install_systemd_service` BEFORE the binaries were
//! guaranteed present; splitting the restart into this separately-gated step is
//! the fix. This is the ONLY place the supervisor is started.

use crate::ctx::Ctx;
use crate::cycle::{self, HostServices, Placement, SUPERVISOR_UNIT};
use crate::env::SERVICE_NAME;
use crate::graph::{Step, StepKind, StepOutcome};
use ados_term::exec;

/// Moves the services onto the installed build.
pub struct Start;

impl Step for Start {
    fn id(&self) -> &str {
        "start"
    }
    fn requires(&self) -> &[&str] {
        &["systemd", "fetch_binaries"]
    }
    fn checkpoint(&self) -> Option<&str> {
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Required
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        // Enable is idempotent (the systemd step already enabled it); re-affirm
        // so a re-run from a partial state self-heals.
        let _ = exec::run("systemctl", &["enable", SERVICE_NAME]);

        // From here on a rollback cycles every service, not only the ones whose
        // files changed.
        if let Err(e) = ctx.tx.restarting() {
            return StepOutcome::Failed(format!("could not record the service restart: {e}"));
        }

        // The ONLY supervisor start in the whole install. The binary is
        // guaranteed present because this step requires fetch_binaries.
        let res = cycle::run(
            &Placement::new(&ctx.profile, ctx.host, ctx.hotspot),
            &[],
            &mut HostServices,
        );
        if !res.spawned {
            return StepOutcome::Failed(
                "systemd-run not available to start the supervisor".to_string(),
            );
        }
        if !res.success() {
            return StepOutcome::Failed(format!(
                "starting {SUPERVISOR_UNIT} failed (see journalctl -u {SERVICE_NAME}): {}",
                res.stderr.trim()
            ));
        }
        tracing::info!(
            unit = SUPERVISOR_UNIT,
            "the services run the installed build"
        );
        if ctx.host.is_personal() && !ctx.hotspot {
            release_hotspot_adapters();
        }
        StepOutcome::Ok
    }
}

/// The rule the network daemon writes so NetworkManager leaves the hotspot's
/// adapters alone.
pub(crate) const NM_HOTSPOT_CONF: &str = "/etc/NetworkManager/conf.d/90-ados-hotspot.conf";

/// Give a personal computer's Wi-Fi adapters back to NetworkManager once the
/// hotspot is off. The network daemon that owned the rule no longer runs here.
fn release_hotspot_adapters() {
    if std::fs::remove_file(NM_HOTSPOT_CONF).is_ok() {
        let _ = exec::run("nmcli", &["general", "reload"]);
        tracing::info!("the hotspot is off; NetworkManager manages its adapters again");
    }
}
