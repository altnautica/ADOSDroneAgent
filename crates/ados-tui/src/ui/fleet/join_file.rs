//! Making a join file and writing it where the operator asked. The file holds
//! the Wi-Fi passphrase and a join token, so nothing here shows its
//! contents, not even in an error.

use std::path::{Path, PathBuf};

use ados_protocol::fleet_join::{JoinFile, JOIN_FILE_NAME, MAX_USES};
use serde_json::{json, Value};

use super::{FleetTab, ACTION_TIMEOUT, ROUTE};
use crate::app::{Core, TabId};
use crate::overlay::{Overlay, Ret};
use crate::toast::ToastKind;
use crate::worker::{Purpose, Request};

/// How long a join file admits new drones.
const HOURS: u32 = 24;

/// Where a typed path puts the file: a directory gets the usual name in it.
/// Refused when it could not be written, or would replace something else.
fn destination(typed: &str) -> Result<PathBuf, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type a path".into());
    }
    let mut path = PathBuf::from(typed);
    if path.is_dir() {
        path.push(JOIN_FILE_NAME);
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !parent.is_dir() {
        return Err(format!("No folder {}", parent.display()));
    }
    if path.exists() && JoinFile::read(&path).is_err() {
        return Err("That file exists and is not a join file".into());
    }
    Ok(path)
}

impl FleetTab {
    pub(super) fn ask_join_path(&mut self, core: &mut Core) {
        let place = if core.target.remote {
            " on this machine"
        } else {
            ""
        };
        let mut input = Overlay::input(
            Ret::new(ROUTE, "join_path"),
            "Make a join file",
            format!("Path{place} (the file admits {MAX_USES} drones for {HOURS} h)"),
            &format!("./{JOIN_FILE_NAME}"),
        );
        input.validate = Some(|typed| destination(typed).map(|_| ()));
        input.hint = self.invite.as_ref().filter(|i| i.active).map(|i| {
            format!(
                "The earlier file ({}/{} used) stops working",
                i.uses, i.max_uses
            )
        });
        core.open(Overlay::Input(input));
    }

    /// The body names no network: the ground station takes its router while
    /// that is on, else its hotspot.
    pub(super) fn make_join_file(&mut self, core: &mut Core, typed: &str) {
        match destination(typed) {
            Ok(path) => core.submit(
                Request::new(
                    "POST",
                    "/api/v1/ground-station/fleet/invite",
                    ROUTE,
                    Purpose::Page {
                        tag: "join_file",
                        data: json!({ "path": path }),
                    },
                )
                .body(json!({"hours": HOURS, "max_uses": MAX_USES}))
                .timeout(ACTION_TIMEOUT),
            ),
            Err(e) => core.toast(ToastKind::Error, e),
        }
    }

    /// Write the minted file and say what to do with it.
    pub(super) fn save_join_file(&mut self, core: &mut Core, path: &str, minted: &Value) {
        let Ok(file) = JoinFile::parse(minted.to_string().as_bytes()) else {
            core.toast(
                ToastKind::Error,
                "The ground station did not answer with a join file this console can read",
            );
            return;
        };
        if let Err(e) = file.store(Path::new(path)) {
            core.toast(
                ToastKind::Error,
                format!("Join file not written to {path}: {e}"),
            );
            return;
        }
        let wrote = format!("Join file written to {path}");
        if core.tab != TabId::Fleet || !core.overlays.is_empty() {
            core.toast(ToastKind::Success, wrote);
            return;
        }
        core.open(Overlay::result(
            "Join file",
            vec![
                (ToastKind::Success, wrote),
                (
                    ToastKind::Info,
                    format!(
                        "Admits {} drones over the Wi-Fi network {}",
                        file.max_uses, file.ssid
                    ),
                ),
                (
                    ToastKind::Info,
                    format!("Copy it to each drone's boot partition as {JOIN_FILE_NAME}"),
                ),
                (
                    ToastKind::Warn,
                    "It holds that network's password: delete your copy when you are done".into(),
                ),
            ],
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_refused_before_anything_is_minted_for_it() {
        let dir = std::env::temp_dir().join(format!("ados-tui-join-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("notes.txt");
        std::fs::write(&other, "keep me").unwrap();
        assert_eq!(
            destination(dir.to_str().unwrap()),
            Ok(dir.join(JOIN_FILE_NAME)),
            "a folder gets the usual name"
        );
        assert!(destination("  ").is_err());
        assert!(destination(dir.join("missing/x.json").to_str().unwrap()).is_err());
        assert!(
            destination(other.to_str().unwrap()).is_err(),
            "never over another file"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
