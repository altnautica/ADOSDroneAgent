//! Config + identity: mint the device id, write `/etc/ados/profile.conf` +
//! `/etc/ados/config.yaml`, set the hostname (`--name`), and delegate the display + camera overlay provisioning
//! to the battle-tested driver scripts. Required — the agent will not resolve
//! its profile or identity without it.
//!
//! Ports the pure file-write logic of `scripts/install.d/09-config.sh`
//! (`generate_device_id`, `generate_default_config`, `set_hostname`) and
//! delegates the two boot-config-editing overlay steps
//! (`install-display-overlay.sh` / `install-camera-overlay.sh`) via `exec` —
//! those carry brick-safe snapshot/restore logic that must not be re-ported.
//!
//! The slugify + the config-YAML builder are pure so a unit test exercises them
//! without touching the filesystem.

use std::path::Path;

use crate::ctx::Ctx;
use crate::env;
use crate::graph::{Step, StepKind, StepOutcome};

mod choices;
mod provision;
mod render;

use provision::{
    ensure_device_id, provision_overlays, set_hostname, write_cutover_note, write_default_config,
    write_host_conf, write_profile_conf,
};
pub(crate) use render::default_display_arg;
pub use render::{
    cutover_note_body, default_config_yaml, profile_conf_body, regulatory_block, slugify_hostname,
};

mod peripherals;

mod plugin_keys;

/// Operator config + agent identity provisioning.
pub struct ConfigIdentity;

impl Step for ConfigIdentity {
    fn id(&self) -> &str {
        "config_identity"
    }
    fn requires(&self) -> &[&str] {
        &["venv_agent"]
    }
    fn checkpoint(&self) -> Option<&str> {
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Required
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        // 1. Device id (required: identity is the install's keystone).
        let device_id = match ensure_device_id() {
            Ok(id) => id,
            Err(e) => return StepOutcome::Failed(format!("could not mint device id: {e}")),
        };

        // 2. Persist the resolved profile, the host kind, the default config and
        //    what the operator's flags say about it. The operating region comes
        //    from `--country` or the onboarding choice (unrestricted by
        //    default). A node that boots without one of these runs as something
        //    it was not installed as, so a failed write fails the install.
        let config = Path::new(env::CONFIG_YAML);
        let written = write_profile_conf(
            Path::new(env::PROFILE_CONF),
            &ctx.profile,
            &ctx.channel,
            ctx.args.version.as_deref(),
        )
        .and_then(|()| {
            write_host_conf(
                Path::new(ados_protocol::host_kind::HOST_CONF),
                ctx.host,
                ctx.hotspot,
            )
        })
        .and_then(|()| {
            write_default_config(
                config,
                &device_id,
                ctx.args.name.as_deref(),
                &ctx.profile,
                ctx.region_pinned.as_deref(),
            )
        })
        .and_then(|()| choices::Choices::of(ctx).apply(config, &crate::result::now_iso8601_utc()))
        .and_then(|()| match &ctx.hotspot_passphrase {
            Some(pass) => {
                choices::store_passphrase(Path::new(env::AP_PASSPHRASE_PATH), pass.expose())
            }
            None => Ok(()),
        })
        .and_then(|()| match &ctx.fleet_router_passphrase {
            Some(pass) => choices::store_passphrase(
                Path::new(ados_protocol::fleet_join::FLEET_ROUTER_PSK_FILE),
                pass.expose(),
            ),
            None => Ok(()),
        })
        .and_then(|()| match &ctx.join {
            // The supervisor this install starts joins the network and
            // registers from here, and deletes the file once it is in.
            Some(join) => join.store(Path::new(ados_protocol::fleet_join::PENDING_FILE)),
            None => Ok(()),
        });
        if let Err(e) = written {
            return StepOutcome::Failed(format!("could not write the node configuration: {e}"));
        }

        // 3. Hostname: `--name`, or a drone's own name when it joins a fleet.
        if let Some(name) = choices::hostname(
            ctx.args.name.as_deref(),
            ctx.join.is_some(),
            &env::read_hostname(),
            &device_id,
        ) {
            set_hostname(&name);
        }

        // 4. Delegate the brick-safe overlay provisioning to the driver scripts.
        let source = env::resolve_source_dir(ctx.source_dir.as_deref());
        provision_overlays(ctx, source.as_deref());

        // 5. Provision the first-party plugin trust keys (so signed plugins can
        //    be verified) and seed the default peripheral manifests (so the
        //    Peripherals page renders on a fresh board). Both copy from the
        //    cloned source tree; idempotent + operator-state-preserving.
        plugin_keys::provision_plugin_keys(source.as_deref());
        plugin_keys::provision_named_plugin_keys(&ctx.args.plugin_key);
        peripherals::seed_default_peripherals(source.as_deref());

        // 6. Deploy the operator note describing how to revert the radio
        //    services to the packaged Python fallback.
        write_cutover_note();

        StepOutcome::Ok
    }
}

/// chmod (Unix); a no-op on a non-Unix dev host.
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[cfg(test)]
mod tests;
