//! Non-interactive Wi-Fi join for the silent, flag-driven install.
//!
//! When `--wifi-ssid` is passed, join that network on the management Wi-Fi
//! interface so the operator can later unplug the wired cable -- WITHOUT
//! running the interactive onboarding wizard. This is the headless equivalent
//! of the wizard's Wi-Fi stage: it reuses the exact same nmcli
//! join/verify/persist logic (`crate::wizard::wifi`) and the same two safety
//! rules -- it refuses if the operator's session rides Wi-Fi (never sever the
//! link the install is running over) and never touches the long-range radio
//! adapter (the join is pinned to a resolved management-Wi-Fi interface).
//!
//! Optional by design: a Wi-Fi problem degrades but never aborts the install --
//! the box still comes up on its wired link. A connected-but-unreachable link
//! is torn down rather than persisted, so a dead network is never saved for the
//! next boot.

use crate::ctx::Ctx;
use crate::graph::{Step, StepKind, StepOutcome};
use crate::wizard::wifi::{self, WifiRole};

/// Headless Wi-Fi join (driven by `--wifi-ssid` / `--wifi-pass-file`).
pub struct WifiJoin;

impl Step for WifiJoin {
    fn id(&self) -> &str {
        "wifi_join"
    }
    fn requires(&self) -> &[&str] {
        // After config_identity so the hostname is set before the box appears
        // on the new network, and after network_stack so NetworkManager owns
        // the Wi-Fi interface nmcli drives.
        &["config_identity", "network_stack"]
    }
    fn checkpoint(&self) -> Option<&str> {
        // No checkpoint: re-running an upgrade re-affirms the join + persist
        // idempotently (NetworkManager owns the saved profile).
        None
    }
    fn kind(&self) -> StepKind {
        // Optional: Wi-Fi is a convenience uplink; the wired link still works.
        StepKind::Optional
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        if let Some(skip) = crate::host::personal_skip(ctx, "wifi_join") {
            return skip;
        }
        let ssid = match ctx.args.wifi_ssid.clone() {
            Some(s) if !s.trim().is_empty() => s,
            // No --wifi-ssid: nothing to do (the wizard owns the interactive path).
            _ => return StepOutcome::Skipped,
        };

        // Never reconfigure the radio the operator's SSH session rides on --
        // that would drop the install mid-flight.
        if wifi::session_rides_wifi() {
            tracing::warn!(
                "skipping --wifi-ssid join: the session rides Wi-Fi (would sever the link)"
            );
            return StepOutcome::Skipped;
        }

        let iface = match wifi::management_wifi_iface() {
            Some(i) => i,
            None => {
                return StepOutcome::Failed(
                    "no management Wi-Fi interface found to join --wifi-ssid".into(),
                )
            }
        };

        let password = match ctx.args.wifi_pass_file.as_deref() {
            None => None,
            Some(path) => {
                match read_password_file(std::path::Path::new(path), "--wifi-pass-file") {
                    Ok(pw) => pw,
                    Err(e) => return StepOutcome::Failed(e),
                }
            }
        };
        let password = password.as_deref();

        if let Err(e) = wifi::connect(&iface, &ssid, password, false) {
            return StepOutcome::Failed(format!("Wi-Fi join failed: {e}"));
        }

        // Verify the joined link actually reaches the LAN. A connected-but-dead
        // link must not be persisted -- it would auto-rejoin a dead network on
        // the next boot.
        let reach = wifi::verify_lan_reachable(&iface);
        if !reach.reachable {
            wifi::forget(&ssid);
            return StepOutcome::Failed(
                "Wi-Fi joined but the LAN gateway did not answer; not persisted".into(),
            );
        }

        // Persist: autoconnect on at the main network's priority, a route
        // metric higher than wired (so a plugged cable stays primary),
        // power-save off.
        wifi::persist(&ssid, WifiRole::Primary);
        tracing::info!(iface = %iface, ssid = %ssid, "headless Wi-Fi join complete");

        let backup = match ctx.args.wifi_backup_ssid.clone() {
            Some(b) if !b.trim().is_empty() => b,
            _ => return StepOutcome::Ok,
        };
        let saved = join_backup(&iface, &backup, ctx.args.wifi_backup_pass_file.as_deref());
        if let Err(e) = &saved {
            tracing::warn!(ssid = %backup, error = %e, "backup Wi-Fi join failed");
            wifi::forget(&backup);
        }
        // End on the main network whatever happened to the backup.
        let back = wifi::activate(&ssid)
            .map(|()| wifi::verify_lan_reachable(&iface).reachable)
            .unwrap_or(false);
        if saved.is_err() {
            return StepOutcome::Failed(format!(
                "backup Wi-Fi {backup} did not connect; not saved"
            ));
        }
        if !back {
            return StepOutcome::Failed(format!(
                "backup Wi-Fi {backup} saved, but switching back to {ssid} did not reach the LAN"
            ));
        }
        tracing::info!(ssid = %backup, "backup Wi-Fi saved");
        StepOutcome::Ok
    }
}

/// Join the backup network, check it reaches the LAN and save it at the
/// backup priority.
fn join_backup(iface: &str, ssid: &str, pass_file: Option<&str>) -> Result<(), String> {
    let password = match pass_file {
        None => None,
        Some(path) => read_password_file(std::path::Path::new(path), "--wifi-backup-pass-file")?,
    };
    wifi::connect(iface, ssid, password.as_deref(), false)?;
    if !wifi::verify_lan_reachable(iface).reachable {
        return Err("the LAN gateway did not answer".into());
    }
    wifi::persist(ssid, WifiRole::Backup);
    Ok(())
}

/// Read a Wi-Fi password from `path` (named by `flag` in errors): the first
/// line, without its line ending. An empty password means an open network
/// (`None`).
pub(crate) fn read_password_file(
    path: &std::path::Path,
    flag: &str,
) -> Result<Option<String>, String> {
    let body = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {flag} {}: {e}", path.display()))?;
    let pw = body.lines().next().unwrap_or("").to_string();
    Ok((!pw.is_empty()).then_some(pw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::Checkpoint;

    #[test]
    fn skips_when_no_wifi_ssid_flag() {
        // With no --wifi-ssid, the step is a no-op (Skipped), never a failure.
        let mut ctx = Ctx::for_test(Checkpoint::new());
        assert_eq!(WifiJoin.run(&mut ctx), StepOutcome::Skipped);
    }

    #[test]
    fn skips_on_blank_wifi_ssid() {
        let mut ctx = Ctx::for_test(Checkpoint::new());
        ctx.args.wifi_ssid = Some("   ".to_string());
        assert_eq!(WifiJoin.run(&mut ctx), StepOutcome::Skipped);
    }

    #[test]
    fn step_metadata_is_optional_after_config() {
        assert_eq!(WifiJoin.id(), "wifi_join");
        assert_eq!(WifiJoin.requires(), &["config_identity", "network_stack"]);
        assert!(matches!(WifiJoin.kind(), StepKind::Optional));
        assert!(WifiJoin.checkpoint().is_none());
    }
}
