use super::*;
use crate::binaries::PREBUILT;

#[test]
fn each_hard_gate_failing_means_fail_required() {
    // The MAVLink router is the sole C2 path with no Python fallback, so it
    // is a Hard gate alongside the orchestrator/video/vision set.
    for svc in [
        "ados-supervisor",
        "ados-mavlink-router",
        "ados-video",
        "ados-vision",
    ] {
        let b = PREBUILT.iter().find(|b| b.service == svc).unwrap();
        assert_eq!(b.gate, Gate::Hard, "{svc} must be a Hard gate");
        assert_eq!(
            gate_outcome(b.gate, false),
            Decision::FailRequired,
            "{svc} failing must abort the install"
        );
        // A Hard gate succeeding still continues.
        assert_eq!(gate_outcome(b.gate, true), Decision::Continue);
    }
}

#[test]
fn best_effort_failing_continues() {
    // Pick a couple of best-effort catalog entries.
    for svc in ["ados-tui", "ados-radio", "ados-groundlink"] {
        let b = PREBUILT.iter().find(|b| b.service == svc).unwrap();
        assert_eq!(b.gate, Gate::BestEffort);
        assert_eq!(
            gate_outcome(b.gate, false),
            Decision::Continue,
            "{svc} (best-effort) failing must NOT abort the install"
        );
    }
}

#[test]
fn only_a_local_build_may_install_without_a_signature() {
    // A release download is judged on its signature on every channel; the
    // `.sha256` beside it comes from the same host and proves nothing about
    // origin. Only `--artifacts` bytes, which cannot carry the CI signature,
    // may fall back to their build host's SHA256.
    let stable = ReleaseRef::pinned(&base_or_default(None), "v0.101.0");
    assert_eq!(
        AssetSource::Release {
            release: None,
            host_arch: "aarch64"
        }
        .signature_policy(),
        SignaturePolicy::Required
    );
    assert_eq!(
        AssetSource::Release {
            release: Some(&stable),
            host_arch: "aarch64"
        }
        .signature_policy(),
        SignaturePolicy::Required
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        AssetSource::Local {
            dir: dir.path(),
            host_arch: "aarch64"
        }
        .signature_policy(),
        SignaturePolicy::LocalBuild
    );
}

/// Write an executable shell script at `path` with `body` as its content.
fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    set_executable(path).unwrap();
}

#[cfg(unix)]
#[test]
fn exec_probe_detects_a_rejection_that_fills_the_stderr_pipe() {
    // A loader complaint big enough to fill the ~64 KiB pipe buffer. Reading
    // stderr only after the process is reaped deadlocks here: the child
    // blocks writing, so it never exits, so nothing drains the pipe, so the
    // probe times out and calls a rejected binary runnable. Draining on a
    // separate thread is what makes this terminate at all.
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-chatty-vision");
    write_script(
            &script,
            "printf '%s\\n' \"fake-chatty-vision: /lib/libc.so.6: version GLIBC_2.34 not found\" >&2\n\
             i=0\n\
             while [ $i -lt 2000 ]; do printf '%s\\n' \"padding line to fill the pipe buffer\" >&2; i=$((i+1)); done\n\
             exit 1",
        );
    assert!(
        !binary_execs_on_this_host(&script),
        "a rejection must be detected even when the message fills the pipe"
    );
}

#[cfg(unix)]
#[test]
fn exec_probe_detects_a_glibc_rejection() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-onnx-vision");
    write_script(
            &script,
            "printf '%s\\n' \"fake-onnx-vision: /lib/aarch64-linux-gnu/libc.so.6: version GLIBC_2.34 not found (required by fake-onnx-vision)\" >&2\nexit 1",
        );
    assert!(
        !binary_execs_on_this_host(&script),
        "a GLIBC_-tagged nonzero exit must read as a linker rejection"
    );
}

#[test]
fn exec_probe_accepts_a_binary_that_actually_starts() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-working-vision");
    // Sleeps well past the probe's deadline, mirroring a real service that
    // stays up — the probe must kill it and report success, not hang.
    // `exec` replaces the shell with `sleep` so the probe's kill() reaps
    // the actual long-lived process instead of orphaning it.
    write_script(&script, "exec sleep 5");
    assert!(
        binary_execs_on_this_host(&script),
        "a binary still running past the deadline was accepted by the loader"
    );
}

#[test]
fn exec_probe_treats_an_unrelated_nonzero_exit_as_runnable() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-crashing-vision");
    // Fails fast, but for a reason that has nothing to do with the dynamic
    // loader (e.g. a real startup error against a missing config) — the
    // probe's job is narrowly the GLIBC_ signature, not "did it exit 0".
    write_script(&script, "echo 'config not found' >&2\nexit 1");
    assert!(
        binary_execs_on_this_host(&script),
        "a non-GLIBC_ failure must not be misread as a linker rejection"
    );
}

#[test]
fn a_rev_pin_names_the_per_revision_release() {
    let sha = "3b4b8deec0ffee1234567890abcdef1234567890";
    let pin = pinned_release("edge", Some(sha), None).unwrap();
    assert_eq!(pin.as_deref(), Some(format!("rev-{sha}").as_str()));
    // One release for every asset, so a pinned install cannot place a
    // binary from another commit.
    let release = ReleaseRef::pinned(&base_or_default(None), pin.as_deref().unwrap());
    assert_eq!(
            release.asset_url("ados-supervisor-aarch64"),
            format!(
                "https://github.com/altnautica/ADOSDroneAgent/releases/download/rev-{sha}/ados-supervisor-aarch64"
            )
        );
}

#[test]
fn stable_resolves_every_binary_from_its_own_version_release() {
    // The edge pointer is whatever main last built; a stable install must
    // place the binaries published with the release it installs, and a v-
    // prefixed or bare --version addresses the same release.
    for version in ["0.99.376", "v0.99.376"] {
        let pin = pinned_release("stable", None, Some(version)).unwrap();
        assert_eq!(pin.as_deref(), Some("v0.99.376"));
    }
    // No version means nothing pinned to install: refused, never the edge
    // build.
    assert!(pinned_release("stable", None, None).is_err());
    assert!(pinned_release("stable", None, Some("  ")).is_err());
    // The development channel reads the edge manifest unless --ref pins it.
    assert_eq!(pinned_release("edge", None, Some("0.99.376")), Ok(None));
}

#[test]
fn the_rev_tag_is_the_one_ci_publishes() {
    assert_eq!(rev_release_tag("abc123"), "rev-abc123");
}

#[test]
fn a_missing_rev_release_names_the_path_filter_as_the_reason() {
    // A bare 404 sends the operator looking for a network fault. The likely
    // cause is that the pinned commit touched only the Python tree, which
    // the Rust workflow's path filter does not build — unguessable unless
    // the message says it.
    let msg = rev_release_missing("3b4b8dee");
    assert!(msg.contains("rev-3b4b8dee"), "names the missing tag: {msg}");
    assert!(msg.contains("crates/**"), "names the filter: {msg}");
    assert!(
        msg.contains("src/ados/**"),
        "names the excluded tree: {msg}"
    );
    assert!(
        msg.contains("without --ref"),
        "names the way forward: {msg}"
    );
    assert!(
        msg.contains("changed a workflow"),
        "names a build overtaken by a workflow change: {msg}"
    );
}

#[test]
fn the_release_base_override_wins_only_when_it_says_something() {
    assert_eq!(
        base_or_default(Some("file:///tmp/fake-release")),
        "file:///tmp/fake-release"
    );
    assert_eq!(base_or_default(None), RELEASE_BASE);
    // An exported-but-empty variable is a common accident in a CI shell; it
    // must not turn every asset URL into a relative path.
    assert_eq!(base_or_default(Some("")), RELEASE_BASE);
    assert_eq!(base_or_default(Some("   ")), RELEASE_BASE);
}

#[test]
fn the_release_base_override_is_the_variable_the_bootstrap_exports() {
    // Producer/reader symmetry: `scripts/install.sh` resolves the installer
    // binary from this same base and exports it so the install it execs
    // inherits it. A rename on either side would leave the shell half of a
    // file:// test pointed at the fake tree and the Rust half at GitHub —
    // which reads as a passing test and a fetch that never used the override.
    let bootstrap = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/install.sh")
        .canonicalize()
        .expect("the bootstrap must exist beside the crate it fetches");
    let text = std::fs::read_to_string(&bootstrap).expect("the bootstrap must be readable");
    assert!(
        text.contains(&format!("export {RELEASE_BASE_ENV}")),
        "{} must export {RELEASE_BASE_ENV} so the installer inherits the same base",
        bootstrap.display()
    );
    assert!(
        text.contains(&format!("{RELEASE_BASE_ENV}:-{RELEASE_BASE}")),
        "{} must default {RELEASE_BASE_ENV} to the release base this crate compiles in",
        bootstrap.display()
    );
}

#[test]
fn only_a_full_object_name_can_address_a_per_revision_release() {
    let full = "3b4b8deec0ffee1234567890abcdef1234567890";
    assert!(is_full_object_name(full));
    assert!(!is_full_object_name(&full[..8]));
    assert!(!is_full_object_name("main"));
    assert!(!is_full_object_name(""));
    // And an abbreviated pin that slipped through says which step did not
    // run, instead of blaming the workflow's path filter for a skipped
    // checkout.
    let msg = rev_not_expanded("3b4b8dee");
    assert!(msg.contains("--force"), "names the way forward: {msg}");
    assert!(
        !msg.contains("crates/**"),
        "must not misattribute a skipped checkout to the path filter: {msg}"
    );
}
