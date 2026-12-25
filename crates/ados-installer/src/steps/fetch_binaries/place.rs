//! Placing binaries on disk, executable bits and global symlinks.

use super::*;

/// What a [`place_binary`] did at its destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placed {
    /// The installed binary already had these bytes; nothing was touched.
    Unchanged,
    /// A different binary was there. It is retained at `<dest>.prev`.
    Replaced,
    /// There was no binary.
    Added,
}

/// Install the onnx-enabled `ados-vision` binary together with the ONNX Runtime
/// shared library it dlopens at start. Both must land, AND the binary must
/// actually execve on this host — if the runtime library cannot be fetched, or
/// the placed binary is rejected by the dynamic loader (a glibc floor
/// mismatch), this returns `Err` and the caller falls back to the default
/// vision build.
pub(super) fn install_onnx_vision(
    tx: &mut Transaction,
    sink: &ProgressSink,
    source: &AssetSource<'_>,
) -> anyhow::Result<()> {
    // Both halves of the variant come from the same release as the rest of
    // the install: this path is only reached for a release-sourced
    // `ados-vision` (see `install_service`).
    let vision = Path::new(binaries::PREBUILT_VISION_ONNX.dest);
    let placed = install_one_with_retry(tx, &binaries::PREBUILT_VISION_ONNX, sink, source)?;
    let rest = install_one_with_retry(tx, &binaries::PREBUILT_VISION_ONNX_RUNTIME, sink, source)
        .map_err(|e| anyhow::anyhow!("ONNX Runtime library fetch failed: {e}"))
        .and_then(|_| {
            anyhow::ensure!(
                binary_execs_on_this_host(vision),
                "onnx vision binary rejected by the dynamic loader on this host \
                 (glibc floor mismatch — the board's base image is older than the \
                 onnx build's glibc floor)"
            );
            Ok(())
        });
    if rest.is_err() {
        undo_placement(vision, placed);
    }
    rest
}

/// Take back a [`place_binary`] whose binary turned out unusable: the binary it
/// replaced returns to `dest`, or `dest` is removed when there was none. The
/// next placement then retains the working binary for a rollback, not the
/// unusable one.
pub(super) fn undo_placement(dest: &Path, placed: Placed) {
    let undone = match placed {
        Placed::Unchanged => Ok(()),
        Placed::Replaced => link_over(&prev_sibling(dest), dest),
        Placed::Added => std::fs::remove_file(dest),
    };
    if let Err(e) = undone {
        tracing::warn!(error = %e, dest = %dest.display(), "could not take back the unusable binary");
    }
}

/// `<dest>.dl` sibling used as the verify-then-rename staging path. It lives in
/// the same directory as `dest` so the final `rename` is atomic.
pub(crate) fn dl_sibling(dest: &Path) -> PathBuf {
    env::with_suffix(dest, "dl")
}

/// `<path>.<ext>` sidecar next to `path` (matches `verify_artifact`'s lookup).
pub(super) fn sidecar_path(path: &Path, ext: &str) -> PathBuf {
    env::with_suffix(path, ext)
}

/// The retained previous copy of a placed binary: `<dest>.prev`.
///
/// Kept so a bad upgrade has somewhere to go back to. Until this existed the
/// only documented recovery was reinstalling from a specific git ref, which
/// needs a working shell, internet and a version the operator knows — none of
/// which a customer necessarily has once the upgrade that broke the box has
/// already landed.
pub fn prev_sibling(dest: &Path) -> PathBuf {
    env::with_suffix(dest, "prev")
}

/// Give `to` the contents of `from` and leave `from` where it is. `to` is
/// swapped by a rename, so it is never missing or half-written, and doing it
/// twice changes nothing. A hard link costs no disk; a filesystem without them
/// gets a copy.
pub(crate) fn link_over(from: &Path, to: &Path) -> std::io::Result<()> {
    let swap = env::with_suffix(to, "swap");
    let _ = std::fs::remove_file(&swap);
    if std::fs::hard_link(from, &swap).is_err() {
        std::fs::copy(from, &swap)?;
        env::flush(&std::fs::File::open(&swap)?)?;
    }
    fault::point();
    std::fs::rename(&swap, to)?;
    // Renaming one link of a file over another does nothing and keeps both.
    let _ = std::fs::remove_file(&swap);
    sync_parent(to)
}

/// Place the verified, already-chmod'd `src` at `dest` with a same-directory
/// rename: `dest` is never a half-written file, and a running service that has
/// the old binary mmap'd keeps its old inode (no `ETXTBSY`, no `O_TRUNC` on a
/// live executable).
///
/// The outgoing binary is retained at `<dest>.prev` and the placement recorded
/// in `tx` first, so [`crate::rollback`] can undo it whenever the run stops. A
/// binary that cannot be retained is not replaced: the upgrade would have no
/// way back. Two things leave `<dest>.prev` alone, because it already holds
/// the build to go back to: bytes that are installed already, and a second
/// placement in one transaction.
pub(crate) fn place_binary(
    tx: &mut Transaction,
    src: &Path,
    dest: &Path,
) -> anyhow::Result<Placed> {
    let existed = dest.exists();
    if existed && verify::same_contents(src, dest)? {
        std::fs::remove_file(src)?;
        set_executable(dest)?;
        return Ok(Placed::Unchanged);
    }
    env::flush(&std::fs::File::open(src)?)?;
    if existed && !tx.holds(dest) {
        link_over(dest, &prev_sibling(dest)).map_err(|e| {
            anyhow::anyhow!(
                "could not retain the installed {} for a rollback: {e}",
                dest.display()
            )
        })?;
    }
    tx.record_placement(dest, existed)?;
    std::fs::rename(src, dest).map_err(|e| {
        anyhow::anyhow!("rename {} -> {} failed: {e}", src.display(), dest.display())
    })?;
    sync_parent(dest)?;
    fault::point();
    Ok(if existed {
        Placed::Replaced
    } else {
        Placed::Added
    })
}

fn sync_parent(path: &Path) -> std::io::Result<()> {
    match path.parent() {
        Some(dir) => env::sync_dir(dir),
        None => Ok(()),
    }
}

/// chmod 0755 (Unix); a no-op stub on non-Unix dev hosts.
#[cfg(unix)]
pub(crate) fn set_executable(dest: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(dest, perms)
        .map_err(|e| anyhow::anyhow!("chmod 0755 {} failed: {e}", dest.display()))
}

#[cfg(not(unix))]
pub(crate) fn set_executable(_dest: &Path) -> anyhow::Result<()> {
    Ok(())
}

/// Global commands the install once linked whose target no longer exists. An
/// upgraded box would otherwise keep a dangling command on PATH, so each is
/// removed on every install, the same way `RETIRED_UNITS` prunes unit files.
pub(super) const RETIRED_GLOBAL_LINKS: &[&str] = &["/usr/local/bin/ados-agent"];

/// Install the global `/usr/local/bin/ados*` symlinks (the genuine "symlinks"
/// part). `ados` points into the venv's console script; `ados-supervisor`
/// points at the Rust binary under `/opt/ados/bin` so the operator command is
/// on PATH. This set mirrors the uninstall removal list so the two surfaces
/// never drift. Best-effort: a symlink failure does not abort the install (the
/// binaries are already on disk), but it is logged.
pub(super) fn install_global_symlinks() {
    for link in RETIRED_GLOBAL_LINKS {
        let _ = std::fs::remove_file(link);
    }
    for (target, link) in global_symlinks() {
        // `ln -sf` overwrites an existing link idempotently.
        if !ados_term::exec::run_ok("ln", &["-sf", &target, link]) {
            tracing::warn!(target = %target, link, "global symlink install failed");
        }
    }
}

/// The `(target, link)` pairs [`install_global_symlinks`] creates.
pub(crate) fn global_symlinks() -> [(String, &'static str); 2] {
    [
        (format!("{}/bin/ados", env::VENV_DIR), "/usr/local/bin/ados"),
        (
            format!("{}/ados-supervisor", env::BIN_DIR),
            "/usr/local/bin/ados-supervisor",
        ),
    ]
}
