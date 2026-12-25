//! Process-group-owned media subprocess.
//!
//! The video encoder is spawned as `bash -c "<encoder> | <bridge ffmpeg →
//! rtsp /main>"`, so the encoder and its publish-bridge child share one
//! process group. The Python predecessor reaped only the bash leader's PID on
//! a bare `.kill()`, orphaning the bridge ffmpeg onto the mediamtx `/main`
//! publisher slot → two publishers fought → black video (the v0.46.4 bug).
//!
//! [`ManagedProcess`] makes the fix structural: the leader is an
//! [`ados_proc::GroupChild`] (its own process group; terminated, killed and
//! dropped as a whole group), an SEI publish stage joins that group, and
//! [`kill_orphans`] is the pre-spawn `pgrep` sweep for a straggler left by a
//! previously crashed run (which would otherwise hold the publisher slot).

use std::time::Duration;

use ados_proc::{GroupChild, Spec, StderrMode, StdoutMode};
use tokio::process::{ChildStderr, ChildStdout};
use tokio::task::JoinHandle;

/// A media subprocess (encoder bash pipeline, wfb_tee ffmpeg, SEI tap ffmpeg,
/// mediamtx) running as its own process-group leader.
pub struct ManagedProcess {
    leader: GroupChild,
    /// The publish stage of an SEI-split encoder, in the leader's group.
    companion: Option<tokio::process::Child>,
    /// The in-process SEI pump between the two stages.
    pump: Option<JoinHandle<()>>,
}

impl ManagedProcess {
    /// Spawn `program args...` as a process-group leader. stdout is discarded;
    /// stderr is piped for the caller to drain (rate-limited). `label` is for
    /// log lines only.
    pub fn spawn(label: &str, program: &str, args: &[String]) -> std::io::Result<Self> {
        Self::spawn_with(label, program, args, StdoutMode::Null)
    }

    /// Like [`spawn`](Self::spawn) but pipes stdout so the caller can read it —
    /// the vision-tap shim reads ffmpeg's rawvideo off stdout. Take the handle
    /// with [`take_stdout`](Self::take_stdout).
    pub fn spawn_capturing_stdout(
        label: &str,
        program: &str,
        args: &[String],
    ) -> std::io::Result<Self> {
        Self::spawn_with(label, program, args, StdoutMode::Piped)
    }

    fn spawn_with(
        label: &str,
        program: &str,
        args: &[String],
        stdout: StdoutMode,
    ) -> std::io::Result<Self> {
        let leader = GroupChild::spawn(
            label,
            Spec {
                program,
                args,
                stdout,
                stderr: StderrMode::Piped,
            },
        )?;
        Ok(Self {
            leader,
            companion: None,
            pump: None,
        })
    }

    /// Spawn an SEI-split encoder: `encode` (Annex-B H.264 on stdout) and
    /// `publish` (Annex-B on stdin) in ONE process group, with the in-process
    /// [`crate::sei::pump`] stamping a latency SEI before every VCL NAL between
    /// them. Teardown, liveness and the `Drop` backstop cover all three: the
    /// group is killed as one, and the pipeline reads as exited as soon as
    /// either stage or the pump ends. The publish stage's stderr goes to the
    /// journal; the encode stage's is piped for the caller's drain.
    pub fn spawn_sei_pipeline(
        label: &str,
        encode: &[String],
        publish: &[String],
    ) -> std::io::Result<Self> {
        let (enc_prog, enc_args) = encode
            .split_first()
            .ok_or_else(|| std::io::Error::other("empty encode stage"))?;
        let (pub_prog, pub_args) = publish
            .split_first()
            .ok_or_else(|| std::io::Error::other("empty publish stage"))?;
        let mut pipeline = Self::spawn_with(label, enc_prog, enc_args, StdoutMode::Piped)?;
        let stdout = pipeline
            .leader
            .take_stdout()
            .ok_or_else(|| std::io::Error::other("encode stage has no stdout"))?;
        // On a spawn error `pipeline` drops here and its group is killed.
        let mut publisher = pipeline.leader.spawn_joined(
            Spec {
                program: pub_prog,
                args: pub_args,
                stdout: StdoutMode::Null,
                stderr: StderrMode::Inherit,
            },
            true,
        )?;
        let stdin = publisher
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("publish stage has no stdin"))?;
        pipeline.pump = Some(tokio::spawn(crate::sei::pump(stdout, stdin)));
        pipeline.companion = Some(publisher);
        Ok(pipeline)
    }

    /// Take the piped stdout handle (only present after
    /// [`spawn_capturing_stdout`](Self::spawn_capturing_stdout)).
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.leader.take_stdout()
    }

    /// The OS PID (for `/proc/<pid>/...` reads + liveness checks).
    pub fn pid(&self) -> Option<u32> {
        self.leader.pid()
    }

    /// The display label (for orchestrator log lines).
    pub fn label(&self) -> &str {
        self.leader.label()
    }

    /// Take the piped stderr handle (for the rate-limited drain task).
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.leader.take_stderr()
    }

    /// True while the process (and, for an SEI pipeline, its publish stage
    /// and the pump between them) has not yet exited.
    pub fn is_running(&mut self) -> bool {
        let leader = self.leader.is_running();
        let companion = self
            .companion
            .as_mut()
            .is_none_or(|c| matches!(c.try_wait(), Ok(None)));
        let pump = self.pump.as_ref().is_none_or(|p| !p.is_finished());
        leader && companion && pump
    }

    /// Graceful teardown of the whole process group: `SIGTERM`, wait up to
    /// `grace`, then `SIGKILL`; the publish stage is reaped with it.
    pub async fn terminate(&mut self, grace: Duration) {
        self.leader.terminate(grace).await;
        if let Some(c) = self.companion.as_mut() {
            let _ = c.start_kill();
            let _ = c.wait().await;
        }
        if let Some(p) = self.pump.take() {
            p.abort();
        }
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        // The leader's `GroupChild` drop kills the group.
        if let Some(p) = self.pump.take() {
            p.abort();
        }
    }
}

/// Sweep orphaned subprocesses left by a previously crashed run: `SIGKILL` every
/// process but our own whose command line contains `text`. Best-effort +
/// idempotent; called before every (re)spawn so a stale publisher can't fight
/// the fresh one for the mediamtx `/main` slot or the UDP 5600 wfb ingress.
pub async fn kill_orphans(text: &str) {
    kill_matches(&regex_literal(text)).await;
}

async fn kill_matches(expression: &str) {
    // pgrep missing or wedged → nothing to do.
    let Some(output) = pgrep(expression).await else {
        return;
    };
    let me = std::process::id();
    for line in output.lines() {
        let Ok(pid) = line.trim().parse::<i32>() else {
            continue;
        };
        if pid as u32 == me {
            continue;
        }
        kill_pid(pid);
    }
}

/// [`kill_orphans`] for the processes reading `input` through ffmpeg's `-i`.
/// The whole argument has to match, so a sweep for `/dev/video1` never reaches
/// the encoder that holds `/dev/video10`.
pub async fn kill_input_orphans(input: &str) {
    kill_matches(&input_pattern(input)).await;
}

/// The `pgrep` expression for a process whose ffmpeg input is exactly `input`.
fn input_pattern(input: &str) -> String {
    format!("-i {}( |$)", regex_literal(input))
}

/// `text` as an extended regular expression that matches it literally. A camera
/// URL carries `?`, `.` and `+`, all of which `pgrep` would read as operators.
fn regex_literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `pgrep -f -- <expression>`'s stdout (PIDs, one per line), or `None` when
/// pgrep could not run or did not answer in time. A no-match exit (1) is an
/// empty list, not a failure. The `--` matters: an expression that starts with
/// `-` (`-i /dev/video0`) would otherwise be parsed as a pgrep flag.
async fn pgrep(expression: &str) -> Option<String> {
    const PGREP_TIMEOUT: Duration = Duration::from_secs(5);
    match ados_proc::run::run("pgrep", &["-f", "--", expression], &[], PGREP_TIMEOUT).await {
        ados_proc::RunOutcome::Exited { stdout, .. } => Some(stdout),
        _ => None,
    }
}

/// Sweep only the orphaned *publishers* to `uri`, leaving every process that
/// merely reads that stream alone.
///
/// Why this exists rather than `kill_orphans(uri)`: the encoder publishes the
/// local `main` RTSP stream and the radio tap, the vision tap and the SEI tap
/// all *consume* it, so all four carry the identical URI on their command
/// line. A `pgrep -f <uri>` sweep before an encoder respawn therefore
/// SIGKILLed the three consumers as well — which turned a routine
/// adaptive-bitrate step or attention switch into a radio, vision and
/// latency-probe outage, against the documented contract that a respawn costs
/// a sub-second encoder gap and nothing else.
///
/// Classification is [`cmdline_publishes_to`] over the candidate's real
/// `/proc/<pid>/cmdline`, and it fails CLOSED: a command line that cannot be
/// read or cannot be positively identified as a publisher is never signalled.
pub async fn kill_publisher_orphans(uri: &str) {
    let Some(output) = pgrep(&regex_literal(uri)).await else {
        return;
    };
    let me = std::process::id();
    for line in output.lines() {
        let Ok(pid) = line.trim().parse::<i32>() else {
            continue;
        };
        if pid as u32 == me {
            continue;
        }
        let Some(cmdline) = read_cmdline(pid).await else {
            continue;
        };
        if !cmdline_publishes_to(&cmdline, uri) {
            tracing::debug!(pid, "orphan_sweep_spared_reader");
            continue;
        }
        tracing::info!(pid, "orphan_sweep_killed_stale_publisher");
        kill_pid(pid);
    }
}

/// True when `cmdline` names `uri` as a muxer DESTINATION rather than reading
/// it as an input.
///
/// The URI string is byte-identical on both sides of the stream, so the only
/// discriminator is the syntax around it. Two structural facts do it, and
/// neither is a list of names that can rot:
///
///   * an ffmpeg **output** file is a bare positional — never the value of a
///     flag — while every consumer introduces the stream with one (`-i <uri>`
///     for the three ffmpeg taps, `--rtsp <uri>` for the Python SEI tap). So a
///     token starting with `-` immediately before the URI means reader,
///     whatever that flag is called;
///   * the command line must have declared an output muxer (`-f`) before the
///     URI, which every publish stage in this tree does — plain
///     (`-f rtsp … <uri>`) and `-f tee <branch-spec>` alike.
///
/// GStreamer is the one non-ffmpeg publisher and names its sink as an element
/// property, `rtspclientsink location=<uri>`.
///
/// It fails CLOSED: anything that matches none of these is treated as a reader
/// and survives. That is the safe direction — a surviving stale publisher is
/// refused the mediamtx slot and recovered by the health ladder, whereas a
/// wrongly-killed reader is the operator's radio picture or detection
/// stream going dark.
///
/// Tokenising on whitespace also covers the `bash -c "<encoder> | <publish>"`
/// pipeline arms: procfs joins argv with spaces, and the pipeline string's own
/// spaces split the same way, so the final publish stage is still seen.
pub fn cmdline_publishes_to(cmdline: &str, uri: &str) -> bool {
    let mut prev: Option<&str> = None;
    let mut saw_muxer_flag = false;
    for token in cmdline.split_whitespace() {
        if token.contains(uri) {
            if token.starts_with("location=") {
                return true;
            }
            let is_a_flags_value = prev.is_some_and(|p| p.starts_with('-'));
            if !is_a_flags_value && saw_muxer_flag {
                return true;
            }
        }
        if token == "-f" {
            saw_muxer_flag = true;
        }
        prev = Some(token);
    }
    false
}

/// The candidate's real command line, argv items joined by spaces.
///
/// procfs is the source of truth here rather than `pgrep -a`, whose `-a` flag
/// is procps-only. An unreadable entry (the process exited mid-sweep, or the
/// dev host has no procfs) yields `None`, and the caller treats that as
/// "do not signal".
async fn read_cmdline(pid: i32) -> Option<String> {
    let raw = tokio::fs::read(format!("/proc/{pid}/cmdline")).await.ok()?;
    let joined = String::from_utf8_lossy(&raw).replace('\0', " ");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(target_os = "linux")]
fn kill_pid(pid: i32) {
    use nix::sys::signal::{kill, Signal};
    let _ = kill(nix::unistd::Pid::from_raw(pid), Signal::SIGKILL);
}

#[cfg(not(target_os = "linux"))]
fn kill_pid(_pid: i32) {
    // The orphan sweep only runs on the real (Linux) rig; on the dev host the
    // match is collected but not signalled (keeps tests side-effect-free).
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn spawn_then_terminate_stops_the_process() {
        // `sleep` exists on both Linux and the macOS dev host.
        let mut p = ManagedProcess::spawn("test-sleep", "sleep", &["30".into()]).unwrap();
        assert!(p.pid().is_some());
        assert!(p.is_running());
        p.terminate(Duration::from_secs(1)).await;
        // After terminate the child has been reaped → no longer running.
        assert!(!p.is_running());
    }

    /// The publish stage joins the encode stage's process group from the
    /// daemon's own session; a refused join fails the whole pipeline spawn.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_sei_pipeline_spawns_and_tears_down() {
        let mut p = ManagedProcess::spawn_sei_pipeline(
            "t",
            &["sh".into(), "-c".into(), "sleep 30".into()],
            &["cat".into()],
        )
        .expect("spawn the SEI pipeline");
        assert!(p.is_running());
        p.terminate(Duration::from_secs(1)).await;
        assert!(!p.is_running());
    }

    #[tokio::test]
    async fn stderr_is_takeable_once() {
        let mut p = ManagedProcess::spawn("test-sleep", "sleep", &["30".into()]).unwrap();
        assert!(p.take_stderr().is_some());
        assert!(p.take_stderr().is_none());
        p.terminate(Duration::from_millis(500)).await;
    }

    #[tokio::test]
    async fn kill_orphans_no_match_is_noop() {
        // A pattern that matches nothing must not panic or error.
        kill_orphans("ados-no-such-orphan-pattern-xyzzy").await;
    }

    #[tokio::test]
    async fn kill_publisher_orphans_no_match_is_noop() {
        kill_publisher_orphans("rtsp://localhost:59999/ados-no-such-path-xyzzy").await;
    }

    #[test]
    fn a_sweep_pattern_matches_its_input_literally_and_whole() {
        assert_eq!(
            input_pattern("rtsp://user:p+ss@cam.local/s?channel=1"),
            r"-i rtsp://user:p\+ss@cam\.local/s\?channel=1( |$)"
        );
        assert_eq!(input_pattern("/dev/video1"), "-i /dev/video1( |$)");
        assert_eq!(
            regex_literal(r"a.b\c[d]{e}^$|(f)*"),
            r"a\.b\\c\[d\]\{e\}\^\$\|\(f\)\*"
        );
    }

    #[test]
    fn an_unrecognised_shape_is_treated_as_a_reader() {
        // Fail-closed direction: a consumer this crate does not spawn today,
        // naming the stream through some other flag, must still survive the
        // sweep. Leaving a stale publisher alive costs a mediamtx slot refusal
        // the health ladder already recovers from; killing a reader costs the
        // operator their video.
        let uri = "rtsp://localhost:8554/main";
        for line in [
            format!("some-viewer --url {uri}"),
            format!("some-viewer --source {uri} --out /tmp/x"),
            format!("ffmpeg -f rtsp -i {uri} -f null -"),
            format!("python3 -m thing --stream {uri}"),
        ] {
            assert!(!cmdline_publishes_to(&line, uri), "must be spared: {line}");
        }
        // And the two publisher shapes are still caught.
        assert!(cmdline_publishes_to(
            &format!("ffmpeg -i /dev/video0 -f rtsp -rtsp_transport tcp {uri}"),
            uri
        ));
        assert!(cmdline_publishes_to(
            &format!("gst-launch-1.0 -e v4l2src ! rtspclientsink location={uri} protocols=tcp"),
            uri
        ));
    }
}
