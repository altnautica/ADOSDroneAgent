"""Move the node's units onto the profile the config names."""

from __future__ import annotations

import subprocess

#: The one-shot that moves the units: ``ados-supervisor switch-profile``, run
#: as this transient unit.
SUPERVISOR_BINARY = "/opt/ados/bin/ados-supervisor"
PROFILE_SWITCH_UNIT = "ados-profile-switch"

#: How long the switch may take: the one-shot stops ``ados.target`` (the whole
#: agent), stops and disables the other profile's units, then starts the
#: supervisor.
PROFILE_SWITCH_WAIT_S = 300


def run_profile_switch() -> tuple[bool, str]:
    """Run ``ados-supervisor switch-profile`` as a transient unit and wait for it.

    A profile change is more than a supervisor restart: the previous profile's
    units have to be stopped and disabled, the new profile's enabled, and the
    supervisor stopped first and started after, never restarted (the running
    supervisor revives a unit it supervises the moment it dies). The unit is
    parented by systemd, so a lost operator shell does not leave the switch
    half done.

    Returns ``(ok, message)``: ``ok`` when the switch finished and the
    supervisor started.
    """
    cmd = [
        "systemd-run",
        f"--unit={PROFILE_SWITCH_UNIT}",
        "--collect",
        "--wait",
        "--quiet",
        SUPERVISOR_BINARY,
        "switch-profile",
    ]
    try:
        result = subprocess.run(
            cmd, check=False, capture_output=True, text=True, timeout=PROFILE_SWITCH_WAIT_S
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return False, f"profile switch unavailable: {exc}"
    if result.returncode == 0:
        return True, "profile switch completed via systemd-run"
    stderr = (result.stderr or "").strip()
    detail = f": {stderr}" if stderr else ""
    return False, (
        f"profile switch failed (exit {result.returncode}){detail}; "
        f"see journalctl -u {PROFILE_SWITCH_UNIT}"
    )
