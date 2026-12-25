//! Deciding where the service binaries come from, and proving the release is
//! there, before anything on the node changes.
//!
//! The agent package is installed before the binaries are fetched. A release
//! that cannot be reached or was never published used to surface in between,
//! with the new package already beside the old binaries. The `release_probe`
//! step settles it first; the fetch then reads the same answer.

use super::*;

/// Where this run's service binaries come from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourcePlan {
    /// The release that supplies every entry the `--artifacts` directory does
    /// not, or `None` when no entry needs one.
    pub release: Option<ReleaseRef>,
    /// The files in the `--artifacts` directory this install has no use for.
    pub ignored: Vec<String>,
}

/// The run's [`SourcePlan`], decided on the first call and kept on `ctx`.
/// `step` is the running step, for its progress lines. An abbreviated `--ref`
/// is refused: it names no release until the source checkout expands it.
pub(crate) fn plan_sources(ctx: &mut Ctx, step: &str) -> Result<SourcePlan, String> {
    if let Some(plan) = &ctx.sources {
        return Ok(plan.clone());
    }
    let plan = decide(ctx, step, &release_base())?;
    ctx.sources = Some(plan.clone());
    Ok(plan)
}

/// [`plan_sources`] against the release tree at `base`.
fn decide(ctx: &Ctx, step: &str, base: &str) -> Result<SourcePlan, String> {
    // The release publishes both arches. An entry missing from a local
    // `--artifacts` dir still falls back to the release, but only for an
    // arch the release carries: the assets are per-arch, so a fallback can
    // never land a binary built for a different machine.
    let release_assets = env::arch_has_release_assets(&ctx.env.arch);
    if !release_assets && ctx.artifacts.is_none() {
        return Err(no_release_assets(&ctx.env.arch));
    }

    // Every release-sourced asset of one install comes from one release:
    // `rev-<sha>` for `--ref`, `v<X.Y.Z>` for stable, and on unpinned edge
    // the `rev-<sha>` the signed `prebuilt-main` manifest names.
    let rev = ctx.rev.as_deref();
    if let Some(rev) = rev.filter(|r| !is_full_object_name(r)) {
        return Err(rev_not_expanded(rev));
    }
    let pin = pinned_release(&ctx.channel, rev, ctx.args.version.as_deref())?;

    // `--artifacts <dir>`: validate the directory BEFORE anything touches the
    // network — a request that cannot mean what the operator meant should cost
    // nothing and say why.
    let artifacts = ctx.artifacts.as_deref();
    let ignored = match artifacts {
        Some(dir) => validate_artifacts_dir(dir)?,
        None => Vec::new(),
    };

    // Resolve the release only when some entry will be fetched from it.
    let bins = binaries::for_profile(&ctx.profile);
    let needs_release = bins
        .iter()
        .any(|b| artifacts.is_none_or(|d| local_artifact(d, b, env::arch()).is_none()));
    if !release_assets || !needs_release {
        return Ok(SourcePlan {
            release: None,
            ignored,
        });
    }

    let sink = &ctx.progress;
    sink.activity(
        step,
        match pin.as_deref() {
            Some(tag) => format!("checking the {tag} release"),
            None => format!("reading the {} manifest", manifest::POINTER_TAG),
        },
    );
    // A fresh, randomly named directory created exclusively with mode 0700, so
    // nothing another local user pre-created can stand in for a verified file.
    let scratch = tempfile::Builder::new()
        .prefix("ados-installer-release-")
        .tempdir()
        .map_err(|e| format!("could not create temp dir: {e}"))?;
    let release = resolve_release(base, pin.as_deref(), scratch.path()).map_err(|e| {
        format!(
            "{e}. An edge install fetches its binaries from the release this \
             manifest names; pin one with --ref <sha> if the pointer is unreachable."
        )
    })?;
    if let Some(m) = release.manifest() {
        sink.sub_log(
            step,
            &format!("edge build {} (agent {})", release.tag(), m.agent_version),
        );
    } else {
        // A pinned release is probed: without this the first Hard-gate binary
        // aborts with a bare "could not be installed", which reads as a broken
        // download rather than as the far likelier "that release never
        // published binaries".
        let sample = bins
            .iter()
            .find(|b| b.gate == Gate::Hard)
            .copied()
            .unwrap_or(binaries::default_vision_binary());
        if !pinned_release_published(&release, sample, scratch.path()) {
            return Err(match rev {
                Some(rev) => rev_release_missing(rev),
                None => version_release_missing(release.tag()),
            });
        }
    }
    Ok(SourcePlan {
        release: Some(release),
        ignored,
    })
}

/// Resolves and probes the release before the agent package is replaced.
pub struct ReleaseProbe;

impl Step for ReleaseProbe {
    fn id(&self) -> &str {
        "release_probe"
    }
    fn requires(&self) -> &[&str] {
        // `deps` brings curl and minisign.
        &["deps"]
    }
    fn checkpoint(&self) -> Option<&str> {
        // The answer lives on the run, so every run asks again.
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Required
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        if !ctx.env.supported_arch {
            return StepOutcome::Skipped;
        }
        if !ctx.force && ctx.checkpoint.is_done(CHECKPOINT) {
            return StepOutcome::Skipped;
        }
        // An abbreviated `--ref` is probed as soon as the staged checkout has
        // expanded it, still before the installed package is touched.
        if ctx.rev.as_deref().is_some_and(|r| !is_full_object_name(r)) {
            return StepOutcome::Skipped;
        }
        match plan_sources(ctx, self.id()) {
            Ok(_) => StepOutcome::Ok,
            Err(msg) => StepOutcome::Failed(msg),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::Checkpoint;

    const REV: &str = "3b4b8deec0ffee1234567890abcdef1234567890";

    fn pinned_ctx(dir: &Path) -> Ctx {
        let mut ctx = Ctx::for_test(Checkpoint::with_root(dir.join("checkpoints")));
        ctx.env.arch = "aarch64".into();
        ctx.env.supported_arch = true;
        ctx.profile = "drone".into();
        ctx.channel = "edge".into();
        ctx.rev = Some(REV.into());
        ctx
    }

    /// The release tree is served over `file://`, which curl speaks, so the
    /// real probe runs with no network.
    #[test]
    fn a_pinned_release_that_was_never_published_is_refused_by_the_probe() {
        let root = tempfile::tempdir().unwrap();
        let base = format!("file://{}", root.path().display());
        let ctx = pinned_ctx(root.path());
        assert_eq!(
            decide(&ctx, "release_probe", &base),
            Err(rev_release_missing(REV))
        );

        let sample = binaries::for_profile("drone")
            .into_iter()
            .find(|b| b.gate == Gate::Hard)
            .unwrap();
        let release = root.path().join(format!("rev-{REV}"));
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(
            release.join(format!("{}.sha256", sample.asset_name("aarch64"))),
            "digest",
        )
        .unwrap();
        let plan = decide(&ctx, "release_probe", &base).unwrap();
        assert_eq!(plan.release.unwrap().tag(), format!("rev-{REV}"));
    }

    #[test]
    fn the_probe_leaves_an_abbreviated_pin_to_the_checkout() {
        let root = tempfile::tempdir().unwrap();
        let mut ctx = pinned_ctx(root.path());
        ctx.rev = Some(REV[..8].into());
        assert_eq!(ReleaseProbe.run(&mut ctx), StepOutcome::Skipped);
        assert!(ctx.sources.is_none());
        assert_eq!(
            plan_sources(&mut ctx, "fetch_binaries"),
            Err(rev_not_expanded(&REV[..8]))
        );
    }

    #[test]
    fn the_fetch_reads_the_answer_the_probe_gave() {
        let root = tempfile::tempdir().unwrap();
        let mut ctx = pinned_ctx(root.path());
        let plan = SourcePlan {
            release: Some(ReleaseRef::pinned("file:///nowhere", "rev-x")),
            ignored: Vec::new(),
        };
        ctx.sources = Some(plan.clone());
        assert_eq!(plan_sources(&mut ctx, "fetch_binaries"), Ok(plan));
    }
}
