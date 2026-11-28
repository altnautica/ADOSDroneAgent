//! Operator UI bundles: stage the built dashboard and cockpit from the source
//! tree into [`env::SHARE_DIR`] (`/opt/ados/share/{dashboard,cockpit}`), where
//! the native HTTP front serves them.
//!
//! The bundles are committed build output (`scripts/build-dashboard.sh`,
//! `scripts/build-cockpit.sh`), so both install channels carry them in the
//! source tree `venv_agent` records: the edge clone, or the stable release's
//! signed deploy bundle. They are not Python package data.
//!
//! Each bundle is copied into a `<name>.staging` sibling and swapped over the
//! live one, so the front never serves a half-copied tree.
//!
//! Runs after `health`: every required step has passed by then, so a rollback
//! never has to put an older bundle back. Optional: a node without its UI still
//! flies; the front answers 503 for the missing bundle.

use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::env;
use crate::graph::{Step, StepKind, StepOutcome};
use crate::steps::venv_agent::{promote_staging, staging_dest};

/// Each served bundle: its directory name under [`env::SHARE_DIR`] and the
/// committed build output it is staged from, relative to the source tree.
pub const BUNDLES: &[(&str, &str)] = &[
    ("dashboard", "src/ados/dashboard/static"),
    ("cockpit", "src/ados/cockpit/static"),
];

/// Copy the directory tree `src` into `dest`, which must not exist.
fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Stage one bundle: copy `src` (which must hold an `index.html`) over `dest`
/// through a staging sibling.
pub fn stage_bundle(src: &Path, dest: &Path) -> Result<(), String> {
    if !src.join("index.html").is_file() {
        return Err(format!("{} has no index.html", src.display()));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let staging = staging_dest(dest);
    let _ = std::fs::remove_dir_all(&staging);
    if let Err(e) = copy_tree(src, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("copy {}: {e}", src.display()));
    }
    promote_staging(&staging, dest).map_err(|e| format!("{e:#}"))
}

/// Stage every bundle from `source` into `share`, returning one message per
/// bundle that could not be staged.
pub fn stage_all(source: &Path, share: &Path) -> Vec<String> {
    BUNDLES
        .iter()
        .filter_map(|(name, rel)| {
            stage_bundle(&source.join(rel), &share.join(name))
                .err()
                .map(|e| format!("{name}: {e}"))
        })
        .collect()
}

/// Stages the dashboard and cockpit bundles into the share dir.
pub struct UiBundles;

impl Step for UiBundles {
    fn id(&self) -> &str {
        "ui_bundles"
    }
    fn requires(&self) -> &[&str] {
        &["health"]
    }
    fn checkpoint(&self) -> Option<&str> {
        // Every run restages: an upgrade brings new bundles.
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Optional
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        let Some(source) = env::resolve_source_dir(ctx.source_dir.as_deref()) else {
            return StepOutcome::Failed(
                "no agent source tree to stage the dashboard and cockpit bundles from".into(),
            );
        };
        let failed = stage_all(&source, &PathBuf::from(env::SHARE_DIR));
        if failed.is_empty() {
            ctx.progress.sub_log(
                "ui_bundles",
                &format!("✓ dashboard and cockpit staged in {}", env::SHARE_DIR),
            );
            StepOutcome::Ok
        } else {
            StepOutcome::Failed(failed.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_bundle(dir: &Path, entry: &str) {
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), entry).unwrap();
        std::fs::write(dir.join("assets/app-1a2b.js"), "console.log(1)").unwrap();
    }

    #[test]
    fn both_bundles_are_staged_from_the_source_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, share) = (tmp.path().join("source"), tmp.path().join("share"));
        for (_, rel) in BUNDLES {
            write_bundle(&source.join(rel), "<html>v1</html>");
        }
        assert!(stage_all(&source, &share).is_empty());
        for (name, _) in BUNDLES {
            let dest = share.join(name);
            assert_eq!(
                std::fs::read_to_string(dest.join("index.html")).unwrap(),
                "<html>v1</html>"
            );
            assert!(dest.join("assets/app-1a2b.js").is_file());
        }
    }

    #[test]
    fn an_upgrade_replaces_the_bundle_and_drops_stale_assets() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("share/cockpit"));
        write_bundle(&src, "<html>v1</html>");
        stage_bundle(&src, &dest).unwrap();
        std::fs::write(dest.join("assets/old-9f.js"), "stale").unwrap();

        std::fs::write(src.join("index.html"), "<html>v2</html>").unwrap();
        stage_bundle(&src, &dest).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("index.html")).unwrap(),
            "<html>v2</html>"
        );
        assert!(!dest.join("assets/old-9f.js").exists());
        assert!(!staging_dest(&dest).exists());
    }

    #[test]
    fn a_tree_without_an_entry_is_refused_and_the_live_bundle_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let (good, empty) = (tmp.path().join("good"), tmp.path().join("empty"));
        let dest = tmp.path().join("share/dashboard");
        write_bundle(&good, "<html>live</html>");
        stage_bundle(&good, &dest).unwrap();
        std::fs::create_dir_all(&empty).unwrap();

        assert!(stage_bundle(&empty, &dest).is_err());
        assert_eq!(
            std::fs::read_to_string(dest.join("index.html")).unwrap(),
            "<html>live</html>"
        );
    }

    /// The bundles the build scripts commit are the ones this step stages, so
    /// a checkout always carries both.
    #[test]
    fn the_committed_bundles_exist_where_the_step_reads_them() {
        let agent = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for (name, rel) in BUNDLES {
            assert!(
                agent.join(rel).join("index.html").is_file(),
                "the committed {name} bundle is missing at {rel}"
            );
        }
    }
}
