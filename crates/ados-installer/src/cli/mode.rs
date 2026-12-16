//! Resolve the install run-mode from parsed arguments.
//!
//! The mode picks which step chain the installer assembles. The resolution
//! combines the parsed flags with the caller's install-presence probe result:
//! a flagless run on an already-installed box resolves to `Upgrade`, the same
//! invocation on a fresh box to `FreshInstall`.

use ados_term::progress::ModeFlags;

use super::args::Args;

/// The render-mode flags of the parsed command line.
pub fn render_flags(args: &Args) -> ModeFlags {
    ModeFlags {
        json: args.json,
        quiet: args.quiet,
        plain: args.plain,
    }
}

/// What the installer is being asked to do this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// First-time install: run the full step chain.
    FreshInstall,
    /// Upgrade an existing install in place.
    Upgrade,
    /// `--force`: clear checkpoints and reinstall from scratch.
    ForceReinstall,
    /// Remove the agent.
    Uninstall,
    /// Print install status and exit.
    Status,
}

impl RunMode {
    /// Derive the mode from flags. Precedence: explicit actions
    /// (status, uninstall) first, then force, then upgrade, else a fresh
    /// install or — on a box that already carries an install — an upgrade.
    ///
    /// `already_installed` is the result of the install-presence probe.
    ///
    /// A FLAGLESS re-run on an installed box is an `Upgrade`, not a
    /// `FreshInstall`. It used to resolve to `FreshInstall`, which does not
    /// clear checkpoints — so the resume markers from the first install made
    /// the graph skip every provisioning step and the run reported `ok` having
    /// changed nothing. Re-running the documented one-liner is exactly what an
    /// operator does to pick up a fix, and it is the one command they reach for
    /// when something is wrong; reporting success for a no-op install is the
    /// green check that measures nothing.
    pub fn resolve(args: &Args, already_installed: bool) -> RunMode {
        if args.status {
            return RunMode::Status;
        }
        if args.uninstall {
            return RunMode::Uninstall;
        }
        if args.force {
            return RunMode::ForceReinstall;
        }
        if args.upgrade || already_installed {
            return RunMode::Upgrade;
        }
        RunMode::FreshInstall
    }

    /// True when the mode runs the install step chain (vs a pure action).
    pub fn runs_install_chain(self) -> bool {
        matches!(
            self,
            RunMode::FreshInstall | RunMode::Upgrade | RunMode::ForceReinstall
        )
    }

    /// True when checkpoints must be cleared before the run.
    ///
    /// Both a force reinstall and an upgrade clear them. An upgrade MUST: the
    /// per-step checkpoints (`venv`, `systemd`, `global-symlinks`,
    /// `radio-driver`, `deps`) exist to resume an interrupted FRESH install, so
    /// if they survive into an upgrade the graph would skip the very steps that
    /// refetch the new code, units, and prebuilt binaries — `--upgrade` would
    /// silently do nothing. Clearing them makes the upgrade re-clone + reinstall
    /// the agent package, redeploy the units, re-fetch the binaries, and top up
    /// system packages (a new version may need new deps). The venv itself is
    /// preserved on upgrade (only `--force` rebuilds it).
    pub fn clears_checkpoints(self) -> bool {
        matches!(self, RunMode::ForceReinstall | RunMode::Upgrade)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_fresh_install() {
        assert_eq!(
            RunMode::resolve(&Args::default(), false),
            RunMode::FreshInstall
        );
    }

    #[test]
    fn status_wins_over_everything() {
        let a = Args {
            status: true,
            force: true,
            upgrade: true,
            ..Args::default()
        };
        assert_eq!(RunMode::resolve(&a, true), RunMode::Status);
    }

    #[test]
    fn uninstall_wins_over_install_flags() {
        let a = Args {
            uninstall: true,
            upgrade: true,
            ..Args::default()
        };
        assert_eq!(RunMode::resolve(&a, true), RunMode::Uninstall);
    }

    #[test]
    fn force_implies_force_reinstall() {
        let a = Args {
            force: true,
            ..Args::default()
        };
        let m = RunMode::resolve(&a, true);
        assert_eq!(m, RunMode::ForceReinstall);
        assert!(m.clears_checkpoints());
        assert!(m.runs_install_chain());
    }

    #[test]
    fn upgrade_flag_is_upgrade() {
        let a = Args {
            upgrade: true,
            ..Args::default()
        };
        let m = RunMode::resolve(&a, true);
        assert_eq!(m, RunMode::Upgrade);
        // An upgrade must clear checkpoints so the agent/units/binaries
        // actually refetch — otherwise the resume checkpoints make it a no-op.
        assert!(m.clears_checkpoints());
        assert!(m.runs_install_chain());
    }

    #[test]
    fn flagless_rerun_on_an_installed_box_is_an_upgrade_that_reprovisions() {
        // Re-running the documented one-liner to pick up a fix used to resolve
        // to FreshInstall, which preserves the first install's resume
        // checkpoints — so every provisioning step was skipped and the run
        // still reported ok. It must clear them and actually do the work.
        let m = RunMode::resolve(&Args::default(), true);
        assert_eq!(m, RunMode::Upgrade);
        assert!(m.clears_checkpoints());
        assert!(m.runs_install_chain());
        // A fresh box is unaffected: still a full first install.
        assert_eq!(
            RunMode::resolve(&Args::default(), false),
            RunMode::FreshInstall
        );
    }
}
