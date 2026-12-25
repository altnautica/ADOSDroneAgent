//! The Cloudflare tunnel: install its token, check the public address reaches
//! this node, and follow its log ([`journal`]).

pub mod journal;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_config::side_effects::tunnel_unit_allowed;
use ados_control_core::probe::{offload, on_path};
use ados_control_core::state::AppState;
use ados_proc::run::{run, RunOutcome};
use ados_protocol::sidecar::write_atomic;
use axum::extract::State;
use axum::Json;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::model::SetupActionResult;
use super::Config;
use crate::routes::config_rw::write_leaves;

const MIN_TOKEN_LEN: usize = 20;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CloudflareTokenRequest {
    /// The tunnel token, or the install command Cloudflare shows with it.
    pub token_or_script: String,
}

/// The token in `text`: what follows `--token` or `service install`, else the
/// whole of it.
fn extract_token(text: &str) -> Result<String, &'static str> {
    const NOT_FOUND: &str = "Cloudflare tunnel token could not be found";
    let words: Vec<&str> = text.split_whitespace().collect();
    let after = words.windows(3).find_map(|w| match w {
        ["--token", token, _] | ["service", "install", token] => Some(*token),
        _ => None,
    });
    // `--token` may also be the last pair of words.
    let last = match words.as_slice() {
        [.., "--token", token] => Some(*token),
        _ => None,
    };
    let candidate = match after.or(last) {
        Some(token) => token,
        None if words.len() == 1 => words[0],
        None => return Err(NOT_FOUND),
    };
    let token = candidate.trim_matches(['\'', '"']);
    if token.is_empty() || token.contains(['\'', '"']) {
        return Err(NOT_FOUND);
    }
    if token.len() < MIN_TOKEN_LEN {
        return Err("Cloudflare tunnel token is too short");
    }
    Ok(token.to_string())
}

fn write_token(path: &Path, token: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_atomic(path, format!("{token}\n").as_bytes(), 0o600)
}

/// `POST /api/v1/setup/remote-access/cloudflare`: store the token and turn the
/// tunnel on. A tunnel that was on already is restarted here to take the new
/// token; otherwise turning it on starts it.
pub async fn install(
    State(state): State<AppState>,
    Json(request): Json<CloudflareTokenRequest>,
) -> Json<SetupActionResult> {
    let token = match extract_token(&request.token_or_script) {
        Ok(token) => token,
        Err(reason) => return Json(SetupActionResult::refused(reason)),
    };
    let config_path = state.paths.config.clone();
    let stored = offload(move || {
        let config = Config::read(&config_path);
        let path = config
            .text("/remote_access/cloudflare/token_path")
            .to_string();
        let was_on = config.text("/remote_access/provider") == "cloudflare"
            && config.on("/remote_access/cloudflare/enabled");
        let unit = config.text("/remote_access/cloudflare/service_name");
        write_token(Path::new(&path), &token).map(|()| (path, was_on, unit.to_string()))
    })
    .await
    .unwrap_or_else(|| Err(std::io::Error::other("the write did not finish")));
    let (token_path, was_on, unit) = match stored {
        Ok(stored) => stored,
        Err(e) => {
            return Json(SetupActionResult::refused(format!(
                "Could not write token: {e}"
            )))
        }
    };
    let leaves = vec![
        ("remote_access.provider", Some(json!("cloudflare"))),
        ("remote_access.cloudflare.enabled", Some(json!(true))),
    ];
    if let Err(reason) = write_leaves(&state.paths.config, leaves).await {
        return Json(SetupActionResult::refused(format!(
            "Cloudflare remote access not saved: {reason}"
        )));
    }
    let restart = if was_on {
        Some(restart_tunnel(&unit).await)
    } else {
        None
    };
    let message = match &restart {
        None => "Cloudflare tunnel token installed and the tunnel enabled.".to_string(),
        Some(Ok(())) => {
            "Cloudflare tunnel token installed and the tunnel restarted with it.".to_string()
        }
        Some(Err(e)) => {
            format!("Cloudflare tunnel token installed, but restarting the tunnel failed: {e}")
        }
    };
    let mut result = SetupActionResult::ok(message)
        .with("token_path", token_path)
        .with("cloudflared_installed", on_path("cloudflared").await);
    if let Some(restart) = restart {
        let error = restart.err().map_or(Value::Null, Value::String);
        let ok = error.is_null();
        let report = json!({ "unit": unit, "ok": ok, "error": error });
        result = result.with("tunnel_restart", report);
    }
    Json(result)
}

/// Restart the tunnel if it is running; a stopped one stays stopped. The unit
/// name is a config value, so only a tunnel's is acted on.
async fn restart_tunnel(unit: &str) -> Result<(), String> {
    if !tunnel_unit_allowed(unit) {
        return Err("unit name refused".into());
    }
    let args = ["--no-block", "try-restart", unit];
    match run("systemctl", &args, &[], Duration::from_secs(10)).await {
        outcome if outcome.success() => Ok(()),
        RunOutcome::Exited { code, stderr, .. } => Err(match stderr.trim() {
            "" => format!("systemctl exited {}", code.unwrap_or(-1)),
            text => text.to_string(),
        }),
        RunOutcome::TimedOut => Err("systemctl did not answer".into()),
        RunOutcome::SpawnFailed(e) | RunOutcome::WaitFailed(e) => Err(e),
    }
}

/// Whether the tunnel's public address reaches this node.
#[derive(Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CloudflareVerifyResponse {
    pub reachable: bool,
    pub status_code: Option<u16>,
    pub latency_ms: Option<u64>,
    pub target_url: Option<String>,
    pub error: Option<String>,
}

/// `GET /api/v1/setup/cloudflare/verify`: ask for this node's status through
/// its public address.
pub async fn verify(State(state): State<AppState>) -> Json<CloudflareVerifyResponse> {
    let path = state.paths.config.clone();
    let target = offload(move || {
        let config = Config::read(&path);
        let url = config.text("/remote_access/cloudflare/setup_url");
        url.trim().to_string()
    })
    .await
    .unwrap_or_default();
    Json(verify_target(&target).await)
}

async fn verify_target(target: &str) -> CloudflareVerifyResponse {
    let refused = |target_url: Option<String>, error: String| CloudflareVerifyResponse {
        target_url,
        error: Some(error),
        ..CloudflareVerifyResponse::default()
    };
    if target.is_empty() {
        let error = "Set the public setup URL in the Cloudflare dashboard before verifying.";
        return refused(None, error.into());
    }
    let named = Some(target.to_string());
    if !target.starts_with("http://") && !target.starts_with("https://") {
        return refused(
            named,
            "Setup URL must start with http:// or https://.".into(),
        );
    }
    let probe = format!("{}/api/v1/setup/status", target.trim_end_matches('/'));
    let started = Instant::now();
    let sent = async { client()?.get(probe).send().await };
    match sent.await {
        Ok(answer) => {
            let status = answer.status().as_u16();
            CloudflareVerifyResponse {
                reachable: status == 200,
                status_code: Some(status),
                latency_ms: Some(started.elapsed().as_millis() as u64),
                target_url: named,
                error: (status != 200).then(|| format!("Public URL returned HTTP {status}.")),
            }
        }
        Err(e) => refused(named, format!("Could not reach the public URL: {e}")),
    }
}

/// An HTTPS client on the bundled roots that follows no redirect: a login page
/// in front of the tunnel is not this node.
fn client() -> reqwest::Result<reqwest::Client> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("rustls accepts the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::recording_route_tests::state_for_profile;

    const TOKEN: &str = "abcdefghijklmnopqrstuvwxyz123456";

    #[test]
    fn a_token_is_taken_from_what_the_operator_pasted() {
        for pasted in [
            TOKEN.to_string(),
            format!("  {TOKEN}\n"),
            format!("sudo cloudflared service install {TOKEN}"),
            format!("cloudflared tunnel run --token '{TOKEN}'"),
            format!("docker run cloudflare/cloudflared tunnel --token {TOKEN} --no-autoupdate"),
        ] {
            assert_eq!(extract_token(&pasted).as_deref(), Ok(TOKEN), "{pasted}");
        }
        for bad in [
            "",
            "   ",
            "two words",
            "cloudflared service install",
            "short",
        ] {
            assert!(extract_token(bad).is_err(), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn a_token_is_stored_for_the_owner_and_the_tunnel_enabled() {
        let (dir, state) = state_for_profile("drone");
        let secret = dir.path().join("secrets/token");
        let config = format!(
            "remote_access:\n  cloudflare:\n    token_path: {}\n    service_name: not-a-tunnel\n",
            secret.display()
        );
        std::fs::write(&state.paths.config, config).unwrap();
        let request = || {
            Json(CloudflareTokenRequest {
                token_or_script: TOKEN.into(),
            })
        };
        let first = install(State(state.clone()), request()).await.0;
        assert!(first.ok, "{}", first.message);
        assert!(!first.data.contains_key("tunnel_restart"));
        assert_eq!(
            std::fs::read_to_string(&secret).unwrap(),
            format!("{TOKEN}\n")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&secret).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let config = Config::read(&state.paths.config);
        assert!(config.on("/remote_access/cloudflare/enabled"));
        assert_eq!(config.text("/remote_access/provider"), "cloudflare");
        // On already: the running tunnel needs a restart, which is refused for
        // a unit that is not a tunnel, and said.
        let again = install(State(state), request()).await.0;
        assert!(again.ok);
        assert_eq!(again.data["tunnel_restart"]["ok"], false);
        assert!(again.message.contains("unit name refused"));
    }

    #[tokio::test]
    async fn a_bad_token_changes_nothing() {
        let (_dir, state) = state_for_profile("drone");
        let before = std::fs::read(&state.paths.config).unwrap();
        let request = Json(CloudflareTokenRequest {
            token_or_script: "short".into(),
        });
        let out = install(State(state.clone()), request).await.0;
        assert!(!out.ok);
        assert_eq!(std::fs::read(&state.paths.config).unwrap(), before);
    }

    #[tokio::test]
    async fn an_address_that_is_not_one_is_not_dialled() {
        assert_eq!(verify_target("").await.target_url, None);
        let odd = verify_target("ftp://x").await;
        assert!(!odd.reachable && odd.error.unwrap().contains("http"));
    }

    #[tokio::test]
    async fn only_a_direct_ok_counts_as_reachable() {
        let app = axum::Router::new()
            .route("/up/api/v1/setup/status", axum::routing::get(|| async {}))
            .route(
                "/login/api/v1/setup/status",
                axum::routing::get(|| async { axum::response::Redirect::to("/up") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let up = verify_target(&format!("{base}/up/")).await;
        assert!(up.reachable && up.error.is_none(), "{up:?}");
        assert_eq!(up.status_code, Some(200));
        let login = verify_target(&format!("{base}/login")).await;
        assert!(!login.reachable);
        assert_eq!(login.status_code, Some(303));
    }
}
