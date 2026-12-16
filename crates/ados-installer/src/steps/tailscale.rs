//! Tailscale: remote reach over the operator's own tailnet.
//!
//! Runs when the wizard's "Reach it from anywhere (Tailscale)" choice is on or
//! a `--tailscale-auth-key` (or `ADOS_TAILSCALE_AUTH_KEY`) was given. It
//! installs Tailscale with its official script when it is missing, then logs
//! the node in. Without a key the login waits for the operator: the closing
//! summary prints the link that approves the node. With a key the node joins
//! at once and is published over HTTPS on the tailnet.
//!
//! The key never appears in a log line, a progress line or a failure reason.
//!
//! Optional: Tailscale that cannot be set up degrades the install, it never
//! aborts it. Linux only; elsewhere the step does nothing.

use std::time::Duration;

use ados_tailscale::{InstallState, TailscaleError};

use crate::cli::args::Secret;
use crate::ctx::Ctx;
use crate::env;
use crate::graph::{Step, StepKind, StepOutcome};

/// How often the step looks at a running install.
const INSTALL_POLL: Duration = Duration::from_secs(2);

/// What the Tailscale step left for the operator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The link that approves the node in the tailnet, while the login waits.
    pub login_url: Option<String>,
    /// The node's HTTPS address on the tailnet, once published.
    pub https_url: Option<String>,
    /// The node joined, but the tailnet issues no HTTPS certificates, so it
    /// could not be published.
    pub https_not_enabled: bool,
}

impl Outcome {
    /// The closing summary's lines for this outcome.
    pub fn summary_lines(&self) -> Vec<String> {
        if let Some(url) = &self.login_url {
            return vec![
                "Approve this node in your Tailscale account:".to_string(),
                url.clone(),
            ];
        }
        if let Some(url) = &self.https_url {
            return vec![format!("Reach it over your tailnet at {url}")];
        }
        if self.https_not_enabled {
            return vec![
                "Joined your tailnet. Turn on HTTPS certificates at".to_string(),
                ados_tailscale::HTTPS_ADMIN_URL.to_string(),
                "then publish it from Remote access.".to_string(),
            ];
        }
        vec!["Joined your tailnet. Publish it over HTTPS from Remote access.".to_string()]
    }
}

/// `message` with every occurrence of the auth key replaced, so no failure
/// text can carry it.
pub fn redact(message: &str, key: Option<&Secret>) -> String {
    match key.map(Secret::expose).filter(|k| !k.is_empty()) {
        Some(k) => message.replace(k, "<redacted>"),
        None => message.to_string(),
    }
}

/// The step.
pub struct Tailscale;

impl Step for Tailscale {
    fn id(&self) -> &str {
        "tailscale"
    }
    fn requires(&self) -> &[&str] {
        // After health, so a node that is up and serving joins the tailnet,
        // and a slow Tailscale install never holds the node coming up.
        &["health"]
    }
    fn checkpoint(&self) -> Option<&str> {
        // No checkpoint: the choice or the key is the request, and a re-run
        // with it finds Tailscale installed and only logs in again.
        None
    }
    fn kind(&self) -> StepKind {
        StepKind::Optional
    }
    fn run(&self, ctx: &mut Ctx) -> StepOutcome {
        let key = ctx.args.tailscale_auth_key.clone();
        if !ctx.tailscale && key.is_none() {
            return StepOutcome::Skipped;
        }
        if !cfg!(target_os = "linux") {
            tracing::warn!("Tailscale setup runs on Linux only; skipped");
            return StepOutcome::Skipped;
        }
        let name = ctx
            .args
            .name
            .clone()
            .or_else(env::current_hostname)
            .unwrap_or_default();
        let hostname =
            ados_tailscale::hostname_for(&name, &ados_protocol::identity::device_id(None));
        ctx.progress
            .activity(self.id(), "setting up Tailscale".to_string());
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => return StepOutcome::Failed(format!("Tailscale setup: {e}")),
        };
        let result = rt.block_on(set_up(key.as_ref().map(Secret::expose), &hostname));
        match result {
            Ok(outcome) => {
                tracing::info!(
                    login_pending = outcome.login_url.is_some(),
                    published = outcome.https_url.is_some(),
                    "tailscale_setup_done"
                );
                ctx.tailscale_outcome = Some(outcome);
                StepOutcome::Ok
            }
            Err(e) => StepOutcome::Failed(redact(&format!("Tailscale setup: {e}"), key.as_ref())),
        }
    }
}

/// Install Tailscale when missing, log in as `hostname`, and with a key
/// publish over HTTPS.
async fn set_up(key: Option<&str>, hostname: &str) -> Result<Outcome, String> {
    if !ados_tailscale::status().await.installed {
        ados_tailscale::install().await.map_err(|e| e.to_string())?;
        wait_for_install().await?;
    }
    let login_url = ados_tailscale::connect(key, hostname)
        .await
        .map_err(|e| e.to_string())?;
    let mut outcome = Outcome {
        login_url,
        ..Outcome::default()
    };
    if key.is_some() && outcome.login_url.is_none() {
        match ados_tailscale::set_https(true).await {
            Ok(status) => outcome.https_url = status.summary().url,
            Err(TailscaleError::HttpsNotEnabled) => outcome.https_not_enabled = true,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(outcome)
}

/// Wait for the background install to end; its own timeout bounds it.
async fn wait_for_install() -> Result<(), String> {
    loop {
        tokio::time::sleep(INSTALL_POLL).await;
        match ados_tailscale::install_job() {
            Some(job) if job.state == InstallState::Running => continue,
            Some(job) if job.state == InstallState::Done => return Ok(()),
            job => {
                let last = job
                    .and_then(|j| j.log_tail.last().cloned())
                    .unwrap_or_default();
                return Err(format!(
                    "the install did not finish ({last}); install by hand with: curl -fsSL https://tailscale.com/install.sh | sh"
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_reason_never_carries_the_key() {
        let key = Secret::new("tskey-auth-k3y");
        let msg = redact("tailscale up --auth-key=tskey-auth-k3y failed", Some(&key));
        assert!(!msg.contains("tskey-auth-k3y"), "{msg}");
        assert!(msg.contains("<redacted>"), "{msg}");
        assert_eq!(redact("no key here", None), "no key here");
    }

    #[test]
    fn the_summary_leads_with_the_login_link() {
        let pending = Outcome {
            login_url: Some("https://login.tailscale.com/a/abc123".into()),
            ..Outcome::default()
        };
        assert_eq!(
            pending.summary_lines(),
            vec![
                "Approve this node in your Tailscale account:".to_string(),
                "https://login.tailscale.com/a/abc123".to_string()
            ]
        );
        let published = Outcome {
            https_url: Some("https://drone-1.example-tailnet.ts.net".into()),
            ..Outcome::default()
        };
        assert_eq!(
            published.summary_lines(),
            vec![
                "Reach it over your tailnet at https://drone-1.example-tailnet.ts.net".to_string()
            ]
        );
        let no_certs = Outcome {
            https_not_enabled: true,
            ..Outcome::default()
        };
        assert!(no_certs.summary_lines()[1].contains("login.tailscale.com/admin/dns"));
    }
}
