//! The three steps that hold a run's changes in one transaction
//! ([`crate::rollback::transaction`]): finish what an interrupted run left,
//! open this run's transaction, and close it once the new build is healthy.
//!
//! - `upgrade_recovery` runs right after `preflight`, whose armed check covers
//!   the service restart a rollback ends in, and before any step that changes
//!   the node.
//! - `upgrade_open` runs once the release has been probed, right before the
//!   agent package is replaced.
//! - `upgrade_commit` runs right after `health`. Until then a failure, a kill or
//!   a power cut takes the node back to the build it had.

use std::path::Path;

use crate::ctx::Ctx;
use crate::cycle::SUPERVISOR_UNIT;
use crate::env;
use crate::graph::{Step, StepKind, StepOutcome};
use crate::rollback;
use crate::rollback::transaction::flush_node;
use crate::steps::systemd::deployed_unit_path;

/// The node's own files an upgrade may rewrite: its config document and the two
/// that say what the node is.
const NODE_FILES: [&str; 3] = [
    env::CONFIG_YAML,
    env::PROFILE_CONF,
    ados_protocol::host_kind::HOST_CONF,
];

/// Rolls back the upgrade a previous run never finished.
pub struct Recover;

impl Step for Recover {
    fn id(&self) -> &str {
        "upgrade_recovery"
    }
    fn requires(&self) -> &[&str] {
        &["preflight"]
    }
    fn checkpoint(&self) -> Option<&str> {
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Required
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        match ctx.tx.lock() {
            Ok(true) => {}
            Ok(false) => {
                return StepOutcome::Failed(
                    "another install is running on this node; wait for it to finish".to_string(),
                )
            }
            Err(e) => return StepOutcome::Failed(format!("could not take the install lock: {e}")),
        }
        match ctx.tx.load() {
            Ok(false) => return StepOutcome::Skipped,
            Ok(true) => {}
            Err(e) => {
                // The journal is moved aside; this run can still land whole.
                tracing::error!(error = %e, "the interrupted upgrade's journal is unreadable");
                ctx.failures.record(self.id(), false);
                return StepOutcome::Ok;
            }
        }
        ctx.progress.activity(
            self.id(),
            "restoring the build an interrupted upgrade replaced".to_string(),
        );
        let report = rollback::roll_back(&mut ctx.tx);
        clear_checkpoints(ctx);
        if report.complete() {
            tracing::warn!("rolled back an interrupted upgrade: {}", report.summary());
        } else {
            // What is left stays in the journal, and this run continues it: a
            // healthy finish still ends on one whole build.
            tracing::error!(
                "an interrupted upgrade was not fully rolled back: {}",
                report.summary()
            );
        }
        ctx.progress.sub_log(
            self.id(),
            &format!("Rolled back an interrupted upgrade: {}", report.summary()),
        );
        StepOutcome::Ok
    }
}

/// Forget which steps completed. Their work was just undone, so a resumed first
/// install must not skip them.
pub fn clear_checkpoints(ctx: &Ctx) {
    if let Err(e) = ctx.checkpoint.clear() {
        tracing::warn!(error = %e, "could not clear the install checkpoints");
    }
}

/// Opens the transaction on a node that already runs the agent.
pub struct Open;

impl Step for Open {
    fn id(&self) -> &str {
        "upgrade_open"
    }
    fn requires(&self) -> &[&str] {
        &["upgrade_recovery", "release_probe"]
    }
    fn checkpoint(&self) -> Option<&str> {
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Required
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        // Without a deployed supervisor there is no build to go back to.
        if !deployed_unit_path(SUPERVISOR_UNIT).is_file() {
            return StepOutcome::Skipped;
        }
        let files = NODE_FILES.map(Path::new);
        match ctx.tx.open(env::installed_agent_version(), &files) {
            Ok(()) => StepOutcome::Ok,
            Err(e) => StepOutcome::Failed(format!("could not save the installed build: {e}")),
        }
    }
}

/// Closes the transaction: the new build is up and healthy.
pub struct Commit;

impl Step for Commit {
    fn id(&self) -> &str {
        "upgrade_commit"
    }
    fn requires(&self) -> &[&str] {
        &["health"]
    }
    fn checkpoint(&self) -> Option<&str> {
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Required
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        if !ctx.tx.is_open() {
            return StepOutcome::Skipped;
        }
        match ctx.tx.close(&mut flush_node) {
            Ok(()) => StepOutcome::Ok,
            Err(e) => StepOutcome::Failed(format!("could not finish the upgrade: {e}")),
        }
    }
}
