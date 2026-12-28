//! The files the fleet flags name, read and checked before the install changes
//! anything: a bad one fails the run while the node is still as it was.

use std::path::Path;

use ados_protocol::fleet_join::JoinFile;

use crate::cli::args::Secret;
use crate::ctx::Ctx;
use crate::steps::wifi_join::read_password_file;

/// Read `--join-file`, `--hotspot-pass-file` and `--fleet-router-pass-file` into
/// the context.
pub(super) fn load(ctx: &mut Ctx) -> Result<(), String> {
    if let Some(path) = ctx.args.join_file.as_deref() {
        let file = JoinFile::read(Path::new(path)).map_err(|e| format!("--join-file: {e}"))?;
        ctx.join = Some(file);
    }
    if let Some(path) = ctx.args.hotspot_pass_file.as_deref() {
        ctx.hotspot_passphrase = Some(read_passphrase(Path::new(path), "--hotspot-pass-file")?);
    }
    if let Some(path) = ctx.args.fleet_router_pass_file.as_deref() {
        ctx.fleet_router_passphrase = Some(read_passphrase(
            Path::new(path),
            "--fleet-router-pass-file",
        )?);
    }
    Ok(())
}

/// The Wi-Fi passphrase in `path`, which `flag` named: its first line, as WPA2
/// takes it (8 to 63 printable ASCII characters).
fn read_passphrase(path: &Path, flag: &str) -> Result<Secret, String> {
    let pass = read_password_file(path, flag)?.unwrap_or_default();
    if !(8..=63).contains(&pass.len()) || !pass.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return Err(format!(
            "{flag} {}: the first line must be a passphrase of 8 to 63 plain characters",
            path.display()
        ));
    }
    if pass.trim() != pass {
        return Err(format!(
            "{flag} {}: the passphrase must not start or end with a space",
            path.display()
        ));
    }
    Ok(Secret::new(pass))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::Checkpoint;

    #[test]
    fn a_passphrase_file_gives_its_first_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pass");
        std::fs::write(&path, "correct horse\nnotes\n").unwrap();
        let read = || read_passphrase(&path, "--hotspot-pass-file");
        assert_eq!(read().unwrap().expose(), "correct horse");
        for bad in ["", "short\n", "caf\u{e9} caf\u{e9}\n", &"x".repeat(64)] {
            std::fs::write(&path, bad).unwrap();
            let why = read().unwrap_err();
            assert!(why.contains("8 to 63"), "{why}");
        }
        std::fs::write(&path, "correct horse \n").unwrap();
        assert!(read().unwrap_err().contains("a space"));
        std::fs::remove_file(&path).unwrap();
        assert!(read().unwrap_err().contains("--hotspot-pass-file"));
    }

    #[test]
    fn the_routers_passphrase_is_kept_apart_from_the_hotspots() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pass");
        std::fs::write(&path, "correct horse\n").unwrap();
        let mut ctx = Ctx::for_test(Checkpoint::new());
        ctx.args.fleet_router_pass_file = Some(path.display().to_string());
        load(&mut ctx).unwrap();
        let kept = ctx.fleet_router_passphrase.as_ref().map(Secret::expose);
        assert_eq!(kept, Some("correct horse"));
        assert!(ctx.hotspot_passphrase.is_none());
        std::fs::write(&path, "short\n").unwrap();
        let why = load(&mut ctx).unwrap_err();
        assert!(why.starts_with("--fleet-router-pass-file"), "{why}");
    }

    #[test]
    fn a_bad_join_file_is_named_and_never_reaches_the_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ados-join.json");
        std::fs::write(&path, "{\"v\":1}").unwrap();
        let mut ctx = Ctx::for_test(Checkpoint::new());
        ctx.args.join_file = Some(path.display().to_string());
        let why = load(&mut ctx).unwrap_err();
        assert!(
            why.starts_with("--join-file: the join file is not valid"),
            "{why}"
        );
        assert!(ctx.join.is_none());
    }

    #[test]
    fn a_good_join_file_is_kept_whole_and_readable_by_root_alone() {
        let dir = tempfile::tempdir().unwrap();
        let given = dir.path().join("ados-join.json");
        let body = serde_json::json!({
            "v": 1, "ssid": "ADOS-GS-FIELD", "psk": "correct horse", "country": "IN",
            "gs_device_id": "ground-0001", "gs_key": "0c".repeat(32), "gs_addr": "192.168.4.1",
            "token": "ab".repeat(32), "expires_at": 4_000_000_000u64, "max_uses": 24,
        });
        std::fs::write(&given, body.to_string()).unwrap();
        let mut ctx = Ctx::for_test(Checkpoint::new());
        ctx.args.join_file = Some(given.display().to_string());
        load(&mut ctx).unwrap();

        // What the config step does with it, on the pending path.
        let pending = dir.path().join("etc/ados/fleet-join.json");
        ctx.join.as_ref().unwrap().store(&pending).unwrap();
        assert_eq!(JoinFile::read(&pending).ok(), ctx.join);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&pending).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
