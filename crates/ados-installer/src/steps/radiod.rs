//! The userspace radio driver's binary. The release `data/radiod.version`
//! pins is fetched from the driver's own releases, checked against their
//! `SHA256SUMS` and placed at `/opt/ados/bin/ados-radiod` (the previous copy
//! kept for rollback). `--artifacts <dir>` supplies a locally built
//! `ados-radiod` with its `.sha256` instead, as for every other binary.
//!
//! Only a node that runs the driver gets it: one on a profile with a
//! long-range radio whose `video.wfb.backend` is `userspace` (the choice the
//! systemd step's reconcile unmasks the unit on), or one handed a local build.
//! Every other node skips the step, and a node switched to `userspace` later
//! takes the binary on its next installer run. Optional: a node that wants the
//! driver and cannot fetch it reports the install degraded rather than failed.
//! The unit file and the adapter's udev rule ship in `data/` and are deployed
//! with the rest.

use std::path::{Path, PathBuf};

use crate::ctx::Ctx;
use crate::env;
use crate::graph::{Step, StepKind, StepOutcome};
use crate::net;
use crate::steps::fetch_binaries::{dl_sibling, place_binary, set_executable, Placed};
use crate::verify;

/// Where the driver's releases live.
pub const RELEASE_BASE: &str = "https://github.com/altnautica/ADOSRadioDriver/releases/download";
/// Where the binary is installed.
pub const DEST: &str = "/opt/ados/bin/ados-radiod";
/// The checksum list every driver release carries.
pub const SUMS_ASSET: &str = "SHA256SUMS";
/// The source-tree file holding the pinned driver version.
pub const VERSION_FILE: &str = "data/radiod.version";

/// The release target of a normalized installer architecture.
pub fn target(arch: &str) -> Option<&'static str> {
    match arch {
        "aarch64" => Some("aarch64-unknown-linux-gnu"),
        "x86_64" => Some("x86_64-unknown-linux-gnu"),
        _ => None,
    }
}

/// The release asset name for `target`.
pub fn asset(target: &str) -> String {
    format!("ados-radiod-{target}")
}

/// The pinned version out of the version file's contents.
pub fn pinned(contents: &str) -> Option<&str> {
    let v = contents.trim();
    (!v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c)))
    .then_some(v)
}

/// The `SHA256SUMS` line for `asset`, as a one-line `.sha256` sidecar.
pub fn sums_line<'a>(sums: &'a str, asset: &str) -> Option<&'a str> {
    sums.lines().find(|l| {
        let mut it = l.split_whitespace();
        it.next().is_some() && it.next().map(|n| n.trim_start_matches('*')) == Some(asset)
    })
}

/// The locally built driver in an `--artifacts` directory, if it carries one.
fn local_build(artifacts: Option<&Path>) -> Option<PathBuf> {
    artifacts
        .map(|dir| dir.join("ados-radiod"))
        .filter(|p| p.is_file())
}

/// Fetch (or take from `--artifacts`) and verify the binary into `staged`,
/// with its sidecar beside it. `Ok(false)` when the installed binary already
/// matches, so nothing needs placing.
fn stage(ctx: &Ctx, version: &str, target: &str, staged: &Path) -> anyhow::Result<bool> {
    let sidecar = PathBuf::from(format!("{}.sha256", staged.display()));
    if let Some(local) = local_build(ctx.artifacts.as_deref()) {
        std::fs::copy(&local, staged)?;
        std::fs::copy(local.with_extension("sha256"), &sidecar).map_err(|_| {
            anyhow::anyhow!("--artifacts carries ados-radiod without ados-radiod.sha256")
        })?;
        verify::verify_sha256(staged, &sidecar)?;
        return Ok(true);
    }
    let base = format!("{RELEASE_BASE}/v{version}");
    let name = asset(target);
    let sums_path = PathBuf::from(format!("{}.sums", staged.display()));
    net::fetch(&format!("{base}/{SUMS_ASSET}"), &sums_path)?;
    let sums = std::fs::read_to_string(&sums_path)?;
    let _ = std::fs::remove_file(&sums_path);
    let line = sums_line(&sums, &name)
        .ok_or_else(|| anyhow::anyhow!("release v{version} lists no {name} in {SUMS_ASSET}"))?;
    std::fs::write(&sidecar, format!("{line}\n"))?;
    if verify::verify_sha256(Path::new(DEST), &sidecar).is_ok() {
        return Ok(false);
    }
    net::fetch(&format!("{base}/{name}"), staged)?;
    verify::verify_sha256(staged, &sidecar)?;
    Ok(true)
}

/// The userspace radio driver's binary.
pub struct Radiod;

impl Radiod {
    /// The step against the node config at `config`.
    fn install(&self, ctx: &mut Ctx, config: &Path) -> StepOutcome {
        if !ctx.has_long_range_radio() {
            tracing::info!(profile = %ctx.profile, "radio driver skipped (no long-range radio for this device)");
            return StepOutcome::Skipped;
        }
        let backend = ados_config::radio_backend::choice(config);
        if !backend.runs_radio_driver() && local_build(ctx.artifacts.as_deref()).is_none() {
            tracing::info!(
                backend = backend.as_wire(),
                "radio driver skipped (video.wfb.backend does not run it)"
            );
            return StepOutcome::Skipped;
        }
        let Some(target) = target(env::arch()) else {
            return StepOutcome::Failed(format!("no radio driver build for {}", env::arch()));
        };
        let Some(source) = env::resolve_source_dir(ctx.source_dir.as_deref()) else {
            return StepOutcome::Failed("source tree not resolved for the radio driver pin".into());
        };
        let pin = std::fs::read_to_string(source.join(VERSION_FILE)).unwrap_or_default();
        let Some(version) = pinned(&pin) else {
            return StepOutcome::Failed(format!("no radio driver version in {VERSION_FILE}"));
        };
        let staged = dl_sibling(Path::new(DEST));
        let sidecar = PathBuf::from(format!("{}.sha256", staged.display()));
        let mut install = || -> anyhow::Result<bool> {
            if let Some(parent) = Path::new(DEST).parent() {
                std::fs::create_dir_all(parent)?;
            }
            if !stage(ctx, version, target, &staged)? {
                return Ok(false);
            }
            set_executable(&staged)?;
            Ok(place_binary(&mut ctx.tx, &staged, Path::new(DEST))? != Placed::Unchanged)
        };
        let result = install();
        let _ = std::fs::remove_file(&staged);
        let _ = std::fs::remove_file(&sidecar);
        match result {
            Ok(false) => {
                tracing::info!(version, "radio driver already at the pinned release");
                StepOutcome::Ok
            }
            Ok(true) => {
                tracing::info!(version, target, "radio driver installed");
                StepOutcome::Ok
            }
            Err(e) => StepOutcome::Failed(format!("radio driver v{version}: {e}")),
        }
    }
}

impl Step for Radiod {
    fn id(&self) -> &str {
        "radiod"
    }
    fn requires(&self) -> &[&str] {
        // `venv_agent` resolves the source tree that holds the version pin.
        &["venv_agent"]
    }
    fn checkpoint(&self) -> Option<&str> {
        // Every install and upgrade re-checks the pin: a new agent release
        // that moves the pin must land the matching driver.
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Optional
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        self.install(ctx, Path::new(env::CONFIG_YAML))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::Checkpoint;

    /// The step on a drone with `backend` configured, a source tree without a
    /// driver pin (so a run that is not skipped stops before the network), and
    /// optionally a local build of the driver.
    fn outcome(backend: &str, local_build: bool) -> StepOutcome {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.yaml");
        std::fs::write(&config, format!("video:\n  wfb:\n    backend: {backend}\n")).unwrap();
        let artifacts = dir.path().join("artifacts");
        std::fs::create_dir(&artifacts).unwrap();
        if local_build {
            std::fs::write(artifacts.join("ados-radiod"), b"driver").unwrap();
        }
        let mut ctx = Ctx::for_test(Checkpoint::with_root(dir.path()));
        ctx.profile = "drone".into();
        ctx.install_rtl8812eu = true;
        ctx.source_dir = Some(dir.path().to_path_buf());
        ctx.artifacts = Some(artifacts);
        Radiod.install(&mut ctx, &config)
    }

    #[test]
    fn a_node_that_does_not_run_the_driver_skips_it() {
        for backend in ["kernel", "auto"] {
            let got = outcome(backend, false);
            assert!(matches!(got, StepOutcome::Skipped), "{backend}: {got:?}");
        }
    }

    #[test]
    fn the_userspace_backend_or_a_local_build_installs_it() {
        for (backend, local_build) in [("userspace", false), ("kernel", true)] {
            let got = outcome(backend, local_build);
            assert!(matches!(got, StepOutcome::Failed(_)), "{backend}: {got:?}");
        }
    }

    #[test]
    fn release_targets_cover_the_supported_arches() {
        assert_eq!(target("aarch64"), Some("aarch64-unknown-linux-gnu"));
        assert_eq!(target("x86_64"), Some("x86_64-unknown-linux-gnu"));
        assert_eq!(target("riscv64"), None);
        assert_eq!(
            asset("aarch64-unknown-linux-gnu"),
            "ados-radiod-aarch64-unknown-linux-gnu"
        );
    }

    #[test]
    fn the_pin_is_one_version_token() {
        assert_eq!(pinned("0.1.0\n"), Some("0.1.0"));
        assert_eq!(pinned("1.2.0-rc.1"), Some("1.2.0-rc.1"));
        assert_eq!(pinned(""), None);
        assert_eq!(pinned("0.1.0 ; rm -rf /"), None);
        assert_eq!(pinned("../../evil"), None);
    }

    #[test]
    fn the_sums_line_names_exactly_the_asset() {
        let sums = "aa11  ados-radiod-aarch64-unknown-linux-gnu\n\
                    bb22  ados-radiod-aarch64-unknown-linux-gnu.exe\n\
                    cc33 *ados-radiod-x86_64-unknown-linux-gnu\n";
        assert_eq!(
            sums_line(sums, "ados-radiod-aarch64-unknown-linux-gnu"),
            Some("aa11  ados-radiod-aarch64-unknown-linux-gnu")
        );
        assert_eq!(
            sums_line(sums, "ados-radiod-x86_64-unknown-linux-gnu"),
            Some("cc33 *ados-radiod-x86_64-unknown-linux-gnu")
        );
        assert_eq!(sums_line(sums, "ados-radiod-riscv64"), None);
    }

    #[test]
    fn a_sums_line_verifies_the_matching_bytes_only() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("ados-radiod");
        std::fs::write(&bin, b"driver").unwrap();
        let side = dir.path().join("ados-radiod.sha256");
        let check = |digest: &str| {
            let sums = format!("{digest}  ados-radiod-x86_64-unknown-linux-gnu\n");
            let line = sums_line(&sums, "ados-radiod-x86_64-unknown-linux-gnu").unwrap();
            std::fs::write(&side, line).unwrap();
            verify::verify_sha256(&bin, &side)
        };
        check("b4def8217cadae26d4da633fd2a4e58e326cbb5d570afdc3989484da07af3579").unwrap();
        assert!(check(&"0".repeat(64)).is_err(), "wrong digest refused");
    }
}
