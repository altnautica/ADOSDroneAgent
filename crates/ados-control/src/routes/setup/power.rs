//! `POST /api/v1/setup/reboot` and `/shutdown`. The action runs on a short
//! delay, so the answer reaches the client before the network goes down. The
//! armed interlock in front refuses both while the vehicle is armed.

use std::time::Duration;

use ados_proc::run::run;
use axum::Json;

use super::model::SetupActionResult;

const DELAY: Duration = Duration::from_secs(3);

/// Long enough for a busy manager to take the request; a command still
/// running past it has not refused.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// `POST /api/v1/setup/reboot`.
pub async fn reboot() -> Json<SetupActionResult> {
    schedule("reboot");
    Json(SetupActionResult::ok(
        "Reboot scheduled in 3 seconds. The wizard will reconnect automatically.",
    ))
}

/// `POST /api/v1/setup/shutdown`.
pub async fn shutdown() -> Json<SetupActionResult> {
    schedule("poweroff");
    Json(SetupActionResult::ok("Power-off scheduled in 3 seconds."))
}

fn schedule(action: &'static str) {
    tracing::info!(
        action,
        delay_s = DELAY.as_secs(),
        "host power action scheduled"
    );
    tokio::spawn(async move {
        tokio::time::sleep(DELAY).await;
        if !first_success(&candidates(action)).await {
            tracing::error!(action, "every host power command failed");
        }
    });
}

/// The commands that perform `action`, in the order they are tried.
fn candidates(action: &str) -> [Vec<String>; 3] {
    [
        vec!["systemctl".to_string(), action.to_string()],
        vec![format!("/sbin/{action}")],
        vec![action.to_string()],
    ]
}

/// Run each command until one exits zero. One that runs and fails (an
/// inhibitor, a policy refusal) is logged and the next is tried.
async fn first_success(commands: &[Vec<String>]) -> bool {
    for command in commands {
        let Some((program, args)) = command.split_first() else {
            continue;
        };
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let outcome = run(program, &args, &[], COMMAND_TIMEOUT).await;
        if outcome.success() {
            return true;
        }
        tracing::warn!(command = %command.join(" "), ?outcome, "host power command failed");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_is_asked_first() {
        let commands = candidates("reboot").map(|c| c.join(" "));
        assert_eq!(commands, ["systemctl reboot", "/sbin/reboot", "reboot"]);
        assert_eq!(candidates("poweroff")[0].join(" "), "systemctl poweroff");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_command_falls_through_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let marker = |name: &str| dir.path().join(name).display().to_string();
        let sh = |script: String| vec!["/bin/sh".to_string(), "-c".to_string(), script];
        let commands = [
            sh("exit 1".into()),
            vec!["/nonexistent/reboot".into()],
            sh(format!("touch {}", marker("second"))),
            sh(format!("touch {}", marker("third"))),
        ];
        assert!(first_success(&commands).await);
        assert!(dir.path().join("second").exists());
        assert!(
            !dir.path().join("third").exists(),
            "the first success ends it"
        );
        assert!(!first_success(&commands[..2]).await);
    }
}
