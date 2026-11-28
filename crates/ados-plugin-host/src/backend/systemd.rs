//! The systemd service backend and its unit rendering.

use super::*;

/// Render a [`UnitSpec`] as a systemd service unit.
///
/// Every generated plugin unit shares this text: the plugin slice, no start
/// rate limit, the ordering on the plugin host (which loads the loopback guard
/// before any plugin unit can start), the runner environment and token
/// credential, the binds, the resource envelope, the append logs, the plugin's
/// own user in the plugin group, the fixed hardening and exec allowlist, then
/// the capability sandbox (the part a grant or revoke changes).
pub fn render_systemd(spec: &UnitSpec) -> String {
    let mut service: Vec<String> = vec![
        format!("Slice={PLUGIN_SLICE_NAME}"),
        "Type=simple".to_string(),
    ];
    if let Some(dir) = &spec.working_dir {
        service.push(format!("WorkingDirectory={}", dir.display()));
    }
    for (key, value) in &spec.env {
        service.push(format!("Environment={key}={value}"));
    }
    if let Some(file) = &spec.credential {
        service.push(format!(
            "LoadCredential={TOKEN_CREDENTIAL_NAME}:{}",
            file.display()
        ));
    }
    for path in &spec.bind_read_only {
        service.push(format!("BindReadOnlyPaths={}", path.display()));
    }
    for path in &spec.bind_read_write {
        service.push(format!("BindPaths={}", path.display()));
    }
    let exec: Vec<String> = spec.argv.iter().map(|w| exec_word(w)).collect();
    service.push(format!("ExecStart={}", exec.join(" ")));
    let log = spec.log_path.display();
    let res = &spec.resources;
    service.extend([
        format!("Restart={}", spec.restart),
        "RestartSec=2s".to_string(),
        format!("MemoryMax={}M", res.max_ram_mb),
        // The cap as the plugin sees it: a cgroup namespace or
        // ProtectControlGroups can keep it from reading `memory.max`.
        format!(
            "Environment={}={}",
            crate::systemd::ENV_PLUGIN_MEMORY_MAX,
            u64::from(res.max_ram_mb) * 1024 * 1024
        ),
        format!("CPUQuota={}%", res.max_cpu_percent),
        format!("TasksMax={}", res.max_pids),
        format!("StandardOutput=append:{log}"),
        format!("StandardError=append:{log}"),
        format!("User={}", spec.user),
        format!("Group={PLUGIN_GROUP}"),
    ]);
    service.extend(HARDENING_DIRECTIVES.iter().map(|s| s.to_string()));
    service.extend(exec_allowlist(&spec.exec_paths));
    service.push("# ---- capability sandbox (re-rendered on every grant/revoke) ----".to_string());
    service.extend(spec.sandbox_directives.iter().cloned());
    format!(
        "\
[Unit]
Description={description}
After=ados-supervisor.service {PLUGIN_HOST_UNIT}
Requires={PLUGIN_HOST_UNIT}
PartOf=ados-supervisor.service
# No start rate limit: a plugin whose host socket is not up yet must keep
# retrying rather than land in a failed state an operator has to clear by hand.
StartLimitIntervalSec=0

[Service]
{service}

[Install]
WantedBy=ados-supervisor.service
",
        description = spec.description,
        service = service.join("\n"),
    )
}

/// The unit every plugin unit requires and orders after: the loopback guard
/// it loads and its socket server both live in the plugin host.
pub const PLUGIN_HOST_UNIT: &str = "ados-plugin-host.service";

/// The host's systemd major version from `systemctl --version`, or `None` when
/// systemd is absent, does not answer within 5 s, or its banner is unreadable.
pub fn systemd_major() -> Option<u32> {
    let out = ados_proc::Cmd::new("systemctl")
        .arg("--version")
        .run_blocking(std::time::Duration::from_secs(5));
    parse_systemd_major(out.stdout().lines().next()?)
}

/// The major version in a `systemctl --version` banner line:
/// `systemd 247 (247.3-7+deb11u8)` is 247.
pub fn parse_systemd_major(first_line: &str) -> Option<u32> {
    let token = first_line.split_whitespace().nth(1)?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse().ok()
}

/// The sandbox directives a plugin unit carries that systemd `major` ignores
/// as unknown: `ExecPaths=`/`NoExecPaths=` arrived in 248 and
/// `SocketBindAllow=`/`SocketBindDeny=` in 249. A unit still loads without
/// them; the plugin just runs without those restrictions.
pub fn unsupported_sandbox_directives(major: u32) -> Vec<&'static str> {
    let mut out = Vec::new();
    if major < 248 {
        out.extend(["NoExecPaths", "ExecPaths"]);
    }
    if major < 249 {
        out.extend(["SocketBindAllow", "SocketBindDeny"]);
    }
    out
}

/// The oldest systemd that enforces every directive in a plugin unit's
/// sandbox: [`unsupported_sandbox_directives`] is empty from here on.
pub const MIN_SANDBOX_SYSTEMD: u32 = 249;

/// Whether a host on systemd `major` enforces the whole plugin sandbox. An
/// unknown version enforces nothing the host can vouch for.
pub fn sandbox_complete_on(major: Option<u32>) -> bool {
    major.is_some_and(|m| m >= MIN_SANDBOX_SYSTEMD)
}

/// `NoExecPaths=/` plus the allowlist, so the plugin can execute (and map
/// executable code from) only its own tree, its runtime and the shared
/// libraries, never `/bin/sh` or another binary it was not approved to run.
/// Empty when the spec carries no allowlist.
pub fn exec_allowlist(exec_paths: &[String]) -> Vec<String> {
    if exec_paths.is_empty() {
        return Vec::new();
    }
    vec![
        "NoExecPaths=/".to_string(),
        format!("ExecPaths={}", exec_paths.join(" ")),
    ]
}

impl SystemdBackend {
    pub fn new(unit_dir: &Path) -> Self {
        SystemdBackend {
            unit_dir: unit_dir.to_path_buf(),
            run: bounded_runner(),
        }
    }

    /// Substitute the command runner (tests record the argv instead of
    /// invoking systemd).
    pub fn with_runner(mut self, run: CommandRunner) -> Self {
        self.run = run;
        self
    }

    fn systemctl(&self, args: &[&str]) -> Result<(), SupervisorError> {
        (self.run)("systemctl", args)
    }

    /// The shared plugin slice every unit runs in, rewritten whenever its
    /// content differs from this build's, so a changed slice reaches the host.
    fn ensure_slice(&self) -> Result<(), SupervisorError> {
        let path = self.unit_dir.join(PLUGIN_SLICE_NAME);
        if write_if_changed(&path, PLUGIN_SLICE_CONTENT)? {
            self.systemctl(&["daemon-reload"])?;
        }
        Ok(())
    }
}

impl ServiceBackend for SystemdBackend {
    fn install(&self, name: &str, spec: &UnitSpec) -> Result<bool, SupervisorError> {
        self.ensure_slice()?;
        let changed = write_if_changed(&self.unit_dir.join(name), &render_systemd(spec))?;
        if changed {
            self.systemctl(&["daemon-reload"])?;
        }
        Ok(changed)
    }

    fn uninstall(&self, name: &str) -> Result<(), SupervisorError> {
        let path = self.unit_dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => self.systemctl(&["daemon-reload"]),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(SupervisorError(format!("remove {}: {e}", path.display()))),
        }
    }

    fn enable_start(&self, name: &str) -> Result<(), SupervisorError> {
        self.systemctl(&["enable", name])?;
        self.systemctl(&["start", name])
    }

    fn stop_disable(&self, name: &str) -> Result<(), SupervisorError> {
        self.systemctl(&["stop", name])?;
        self.systemctl(&["disable", name])
    }

    fn reset_failed(&self, name: &str) -> Result<(), SupervisorError> {
        self.systemctl(&["reset-failed", name])
    }

    fn restart(&self, name: &str) -> Result<(), SupervisorError> {
        self.systemctl(&["restart", name])
    }

    fn is_active(&self, name: &str) -> Result<bool, SupervisorError> {
        Ok(self.systemctl(&["is-active", "--quiet", name]).is_ok())
    }

    /// Run the probe as a transient unit with exactly what the plugin's
    /// services get: the plugin's own user in the plugin group, the hardening,
    /// the exec allowlist, the resource envelope, the capability sandbox and
    /// the plugin slice. The argv is passed through as separate words; no shell
    /// sees it.
    fn probe(&self, probe: &ProbeSpec) -> Result<(), SupervisorError> {
        let argv = systemd_run_argv(probe);
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        run_bounded(
            "systemd-run",
            &args,
            None,
            PROBE_TIMEOUT + Duration::from_secs(5),
        )
        .map(|_| ())
    }

    fn enforces_sandbox(&self) -> bool {
        true
    }

    /// False on systemd older than [`MIN_SANDBOX_SYSTEMD`] (or one whose
    /// version is unreadable): it drops the exec allowlist or socket policy
    /// as unknown, so the host admits first-party plugins only.
    fn sandbox_complete(&self) -> bool {
        static MAJOR: std::sync::LazyLock<Option<u32>> = std::sync::LazyLock::new(systemd_major);
        sandbox_complete_on(*MAJOR)
    }
}

/// The `systemd-run` arguments that run one readiness probe as a transient,
/// sandboxed unit.
pub fn systemd_run_argv(probe: &ProbeSpec) -> Vec<String> {
    let mut out: Vec<String> = ["--quiet", "--wait", "--pipe", "--collect"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    out.push(format!("--uid={}", probe.user));
    out.push(format!("--gid={PLUGIN_GROUP}"));
    out.push(format!("--slice={PLUGIN_SLICE_NAME}"));
    out.push(format!(
        "--working-directory={}",
        probe.working_dir.display()
    ));
    let res = &probe.resources;
    let mut properties: Vec<String> = HARDENING_DIRECTIVES.iter().map(|s| s.to_string()).collect();
    properties.extend(exec_allowlist(&probe.exec_paths));
    properties.push(format!("MemoryMax={}M", res.max_ram_mb));
    properties.push(format!("CPUQuota={}%", res.max_cpu_percent));
    properties.push(format!("TasksMax={}", res.max_pids));
    properties.push(format!("RuntimeMaxSec={}", PROBE_TIMEOUT.as_secs()));
    properties.extend(probe.sandbox_directives.iter().cloned());
    out.extend(properties.into_iter().map(|p| format!("--property={p}")));
    out.push("--".to_string());
    out.extend(probe.argv.iter().cloned());
    out
}

#[cfg(test)]
mod sandbox_tests {
    use super::*;

    #[test]
    fn the_sandbox_is_complete_only_from_systemd_249() {
        assert!(!sandbox_complete_on(None));
        assert!(!sandbox_complete_on(Some(247)));
        assert!(!sandbox_complete_on(Some(248)));
        assert!(sandbox_complete_on(Some(249)));
        assert!(sandbox_complete_on(Some(259)));
        // The threshold is exactly where no directive is dropped any more.
        assert!(!unsupported_sandbox_directives(MIN_SANDBOX_SYSTEMD - 1).is_empty());
        assert!(unsupported_sandbox_directives(MIN_SANDBOX_SYSTEMD).is_empty());
    }
}
