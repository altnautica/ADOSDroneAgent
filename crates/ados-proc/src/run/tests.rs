use super::*;

const T: Duration = Duration::from_secs(5);

fn sh(script: &str) -> Cmd {
    Cmd::new("sh").args(["-c", script])
}

/// Wait up to a second for `pid` to be gone or a zombie awaiting init.
#[cfg(unix)]
fn gone(pid: &str) -> bool {
    (0..100).any(|_| {
        let dead = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| s.contains(") Z "))
            .unwrap_or(true);
        if !dead {
            std::thread::sleep(Duration::from_millis(10));
        }
        dead
    })
}

#[tokio::test]
async fn captures_exit_code_and_both_streams() {
    let out = run("sh", &["-c", "printf out; printf err >&2; exit 3"], &[], T).await;
    assert_eq!(
        out,
        RunOutcome::Exited {
            code: Some(3),
            stdout: "out".into(),
            stderr: "err".into()
        }
    );
    assert!(!out.success());
    assert_eq!(out.code(), Some(3));
    assert_eq!(out.stdout_if_ok(), None);
}

#[tokio::test]
async fn passes_env_and_reports_success() {
    let out = run("sh", &["-c", "printf \"$X\""], &[("X", "v")], T).await;
    assert!(out.success());
    assert_eq!(out.stdout(), "v");
    assert_eq!(out.stdout_if_ok().map(String::as_str), Some("v"));
}

#[tokio::test]
async fn missing_program_is_a_spawn_failure() {
    let out = run("/nonexistent/ados-proc-test", &[], &[], T).await;
    assert!(matches!(out, RunOutcome::SpawnFailed(_)));
    assert_eq!(out.stdout(), "");
}

#[tokio::test]
async fn a_slow_command_times_out() {
    let out = run("sleep", &["10"], &[], Duration::from_millis(100)).await;
    assert_eq!(out, RunOutcome::TimedOut);
}

#[tokio::test]
async fn stdin_is_fed_and_closed() {
    let out = run_with_stdin("cat", &[], &[], b"secret", T).await;
    assert_eq!(out.stdout_if_ok().map(String::as_str), Some("secret"));
}

#[tokio::test]
async fn stdin_larger_than_a_pipe_does_not_deadlock() {
    // `cat` writes back while the feed is still writing: both pipes exceed
    // their 64 KiB buffers, so a feed-then-wait order would hang.
    let data = vec![b'x'; 1 << 20];
    let out = Cmd::new("cat")
        .stdin(data.clone())
        .output(Duration::from_secs(10))
        .await;
    assert_eq!(out.stdout_if_ok(), Some(&data));
}

#[tokio::test]
async fn output_keeps_binary_stdout() {
    let out = sh("printf '\\377\\330\\000'").output(T).await;
    assert_eq!(
        out.stdout_if_ok().map(Vec::as_slice),
        Some(&[0xFF, 0xD8, 0x00][..])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn runs_in_the_given_directory() {
    let dir = tempfile::tempdir().unwrap();
    let out = Cmd::new("pwd").cwd(dir.path()).run(T).await;
    let want = dir.path().canonicalize().unwrap();
    assert_eq!(out.stdout().trim(), want.to_str().unwrap());
}

#[cfg(unix)]
#[tokio::test]
async fn async_timeout_kills_the_whole_group() {
    let pid_file = tempfile::NamedTempFile::new().unwrap();
    // The grandchild keeps the pipes open; only a group kill ends it.
    let script = format!("sleep 5 & echo $! > {}; wait", pid_file.path().display());
    let started = Instant::now();
    let out = sh(&script).run(Duration::from_millis(200)).await;
    assert_eq!(out, RunOutcome::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(1));
    let pid = std::fs::read_to_string(pid_file.path()).unwrap();
    let pid = pid.trim().to_string();
    assert!(gone(&pid), "grandchild {pid} outlived the group kill");
}

#[test]
fn label_names_program_and_arguments() {
    assert_eq!(
        Cmd::new("iw").args(["wlan0", "info"]).label(),
        "iw wlan0 info"
    );
}

#[test]
fn blocking_captures_exit_code_and_both_streams() {
    let out = sh("printf out; printf err >&2; exit 3").run_blocking(T);
    assert_eq!(
        out,
        RunOutcome::Exited {
            code: Some(3),
            stdout: "out".into(),
            stderr: "err".into()
        }
    );
}

#[cfg(unix)]
#[test]
fn blocking_feeds_stdin_and_honours_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let out = sh("cat; pwd").cwd(dir.path()).stdin("in\n").run_blocking(T);
    let want = dir.path().canonicalize().unwrap();
    assert_eq!(
        out.stdout_if_ok().map(String::as_str),
        Some(format!("in\n{}\n", want.display()).as_str())
    );
}

#[test]
fn blocking_missing_program_is_a_spawn_failure() {
    let out = Cmd::new("/nonexistent/ados-proc-test").run_blocking(T);
    assert!(matches!(out, RunOutcome::SpawnFailed(_)));
}

#[cfg(unix)]
#[test]
fn blocking_timeout_kills_and_reaps_the_child() {
    let pid_file = tempfile::NamedTempFile::new().unwrap();
    let script = format!("echo $$ > {}; exec sleep 5", pid_file.path().display());
    let started = Instant::now();
    let out = sh(&script).run_blocking(Duration::from_millis(100));
    assert_eq!(out, RunOutcome::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(1));
    let pid = std::fs::read_to_string(pid_file.path()).unwrap();
    let pid = pid.trim();
    assert!(!pid.is_empty());
    // Killed and reaped: no zombie entry remains.
    assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
}

#[cfg(unix)]
#[test]
fn blocking_timeout_kills_the_whole_group() {
    let pid_file = tempfile::NamedTempFile::new().unwrap();
    // The grandchild keeps the pipes open; only a group kill ends it.
    let script = format!("sleep 5 & echo $! > {}; wait", pid_file.path().display());
    let out = sh(&script).run_blocking(Duration::from_millis(200));
    assert_eq!(out, RunOutcome::TimedOut);
    let pid = std::fs::read_to_string(pid_file.path()).unwrap();
    let pid = pid.trim().to_string();
    // The grandchild is reparented to init, which reaps it shortly after.
    assert!(gone(&pid), "grandchild {pid} outlived the group kill");
}

#[cfg(unix)]
#[test]
fn blocking_a_member_left_holding_the_pipes_cannot_outrun_the_timeout() {
    let pid_file = tempfile::NamedTempFile::new().unwrap();
    // The leader exits at once; its background child keeps stdout open.
    let script = format!("sleep 5 & echo $! > {}; exit 0", pid_file.path().display());
    let started = Instant::now();
    let out = sh(&script).run_blocking(Duration::from_millis(200));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(out, RunOutcome::TimedOut);
    let pid = std::fs::read_to_string(pid_file.path()).unwrap();
    let pid = pid.trim().to_string();
    assert!(gone(&pid), "left-behind member {pid} outlived the call");
}

#[cfg(windows)]
#[test]
fn a_timed_out_command_takes_its_children_with_it() {
    let started = Instant::now();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // `; true` keeps `sleep` a separate child of `sh` rather than an exec.
    let out = runtime.block_on(sh("sleep 30; true").run(Duration::from_millis(200)));
    assert_eq!(out, RunOutcome::TimedOut);
    // A child left alive holds the output pipes, and the runtime's shutdown
    // waits on their blocked reads.
    drop(runtime);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn foreground_reports_the_exit_status() {
    let status = sh("exit 4").run_foreground().unwrap();
    assert_eq!(status.code(), Some(4));
}
