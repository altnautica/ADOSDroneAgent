"""Profile selection helpers for the onboarding wizard.

The wizard's profile step lets the operator confirm or override the
auto-detected agent profile. Auto-detect lives in
``ados.bootstrap.profile_detect``; its stored result is shaped here so the
wizard's ``SetupStatus`` payload carries the fingerprint without re-running
the probes on every poll.
"""

from __future__ import annotations

import socket
from pathlib import Path
from typing import Any

from ados.core._contracts_generated import PROFILES
from ados.core.config.writer import REMOVE
from ados.setup._persist import persist_config
from ados.setup.models import ProfileSuggestion, SetupActionResult

#: The one-shot that moves the node's units onto a new profile:
#: ``ados-supervisor switch-profile``, run as this transient unit.
SUPERVISOR_BINARY = Path("/opt/ados/bin/ados-supervisor")
PROFILE_SWITCH_UNIT = "ados-profile-switch"

#: Profiles the wizard can pick (and the detector can suggest).
WIZARD_PROFILES = ("drone", "ground_station", "visor")


def _hostname_suggested_profile() -> str | None:
    """Heuristic mapping from system hostname to expected profile.

    Returns one of ``"drone"``, ``"ground_station"`` or ``"visor"`` when the hostname
    matches a well-known prefix the bench uses, or ``None`` when the
    hostname carries no signal. The check is intentionally narrow so
    operators with custom hostnames see no advisory.
    """
    try:
        name = (socket.gethostname() or "").strip().lower()
    except OSError:
        return None
    if not name:
        return None
    if name.startswith(("groundstation", "gcs", "gs-")):
        return "ground_station"
    if name.startswith(("skynode", "drone", "rig-", "uav")):
        return "drone"
    if name.startswith("visor"):
        return "visor"
    return None


def build_profile_suggestion(
    config: Any, snapshot_path: Path | None = None
) -> ProfileSuggestion:
    """Shape the stored profile detection for the wizard.

    The probes scan I2C, open UARTs and read the state socket, so a status
    poll never runs them: it reads the snapshot the boot detection wrote
    (``/run/ados/profile-detect.json``). When no snapshot exists yet the
    detection runs once and stores one. ``POST /api/v1/setup/profile/redetect``
    refreshes it on demand.

    ``config.agent.profile`` is passed through as ``confirmed=True`` only
    when the operator already set an explicit value (anything other than
    ``"auto"``).
    """
    try:
        from ados.bootstrap import profile_detect

        path = snapshot_path or profile_detect.PROFILE_DETECT_JSON
        result = profile_detect.read_detect_snapshot(path)
        if result is None:
            result = profile_detect.redetect(path)
    except Exception:
        result = None
    return _suggestion_from(config, result)


def redetect_profile_suggestion(
    config: Any, snapshot_path: Path | None = None
) -> ProfileSuggestion:
    """Run the probes now, replace the stored snapshot, and shape the result."""
    from ados.bootstrap import profile_detect

    result = profile_detect.redetect(snapshot_path or profile_detect.PROFILE_DETECT_JSON)
    return _suggestion_from(config, result)


def _suggestion_from(config: Any, result: dict[str, Any] | None) -> ProfileSuggestion:
    explicit = str(getattr(config.agent, "profile", "") or "")
    confirmed = explicit in PROFILES
    if result is None:
        return ProfileSuggestion(detected="drone", source="default", confirmed=confirmed)

    detected = str(result.get("profile") or "drone")
    if detected not in WIZARD_PROFILES:
        detected = "drone"

    source = str(result.get("source") or "detected")
    if source not in ("detected", "tiebreaker", "override", "default"):
        source = "detected"

    # Read-only: the suggestion never writes profile.conf. Recording a
    # detected profile is the boot seed's job.
    ground_role = str(getattr(config.ground_station, "role", "direct") or "direct")
    if ground_role not in ("direct", "relay", "receiver"):
        ground_role = "direct"

    return ProfileSuggestion(
        detected=detected,  # type: ignore[arg-type]
        source=source,  # type: ignore[arg-type]
        ground_role_hint=ground_role,  # type: ignore[arg-type]
        ground_score=int(result.get("ground_score", 0) or 0),
        air_score=int(result.get("air_score", 0) or 0),
        visor_score=int(result.get("visor_score", 0) or 0),
        signals={
            str(name): bool(detected)
            for name, detected in (result.get("signals") or {}).items()
        },
        confirmed=confirmed,
        detected_at=result.get("detected_at"),
    )


def _restart_supervisor() -> tuple[bool, str]:
    """Restart `ados-supervisor` via systemd, with a subprocess fallback.

    Returns ``(ok, message)`` so callers can surface the failure mode
    cleanly. The D-Bus path is preferred when available; the subprocess
    fallback uses ``systemctl --no-block restart`` so the API process
    isn't itself killed before the response can be sent.
    """
    try:
        import dbus  # type: ignore

        bus = dbus.SystemBus()
        systemd = bus.get_object(
            "org.freedesktop.systemd1", "/org/freedesktop/systemd1"
        )
        manager = dbus.Interface(systemd, "org.freedesktop.systemd1.Manager")
        manager.RestartUnit("ados-supervisor.service", "replace")
        return True, "supervisor restart dispatched via systemd"
    except Exception:  # pragma: no cover - dbus unavailable on dev hosts
        pass

    try:
        import subprocess

        result = subprocess.run(
            ["systemctl", "--no-block", "restart", "ados-supervisor.service"],
            check=False,
            capture_output=True,
            text=True,
            timeout=5,
        )
        if result.returncode == 0:
            return True, "supervisor restart dispatched via systemctl"
        stderr = (result.stderr or "").strip()
        return False, f"systemctl restart failed: {stderr}"
    except Exception as exc:
        return False, f"supervisor restart unavailable: {exc}"


#: How long ``ados profile set`` waits for the switch it ran: the one-shot stops
#: the supervisor (every ``PartOf=`` unit with it), stops and disables the
#: other profile's units, then starts the supervisor.
PROFILE_SWITCH_WAIT_S = 300


def dispatch_profile_switch(*, wait: bool = False) -> tuple[bool, str]:
    """Run ``ados-supervisor switch-profile`` as a transient unit.

    A profile change is more than a supervisor restart: the previous
    profile's units have to be stopped and disabled, the new profile's
    enabled, and the supervisor stopped first and started after, never
    restarted (the running supervisor revives a unit it supervises the moment
    it dies, and a restart carries every still-active unit of the old profile
    over). The sequence stops this API with the supervisor, and it writes unit
    links this unit's sandbox cannot, so it runs where the display install
    runs: in a transient unit parented by systemd, outside both. The one-shot
    waits a moment before stopping anything, so this response is sent first.

    The API queues the unit (``wait=False``): it is stopped with the
    supervisor. ``ados profile set`` runs from an operator shell outside the
    agent, so it waits (``wait=True``) and reports the switch's own result.

    Returns ``(ok, message)``; without ``wait`` ``ok`` means the unit was
    queued, with it that the switch finished and the supervisor started.
    """
    import subprocess

    cmd = [
        "systemd-run",
        f"--unit={PROFILE_SWITCH_UNIT}",
        "--collect",
        "--wait" if wait else "--no-block",
        "--quiet",
        str(SUPERVISOR_BINARY),
        "switch-profile",
    ]
    try:
        result = subprocess.run(
            cmd,
            check=False,
            capture_output=True,
            text=True,
            timeout=PROFILE_SWITCH_WAIT_S if wait else 10,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return False, f"profile switch unavailable: {exc}"
    if result.returncode == 0:
        if wait:
            return True, "profile switch completed via systemd-run"
        return True, "profile switch dispatched via systemd-run"
    stderr = (result.stderr or "").strip()
    if wait:
        detail = f": {stderr}" if stderr else ""
        return False, (
            f"profile switch failed (exit {result.returncode}){detail}; "
            f"see journalctl -u {PROFILE_SWITCH_UNIT}"
        )
    return False, f"systemd-run failed: {stderr}"


def _effective_profile(config: Any) -> str:
    """The profile the node is running now, underscore form.

    ``agent.profile: auto`` resolves through profile.conf exactly as the
    services do at start, so a change away from an auto-detected profile is
    recognised as a change that needs a restart.
    """
    from ados.core.profile import current_profile_and_role

    profile, _role = current_profile_and_role(config)
    return profile.replace("-", "_")


#: The injector-arbitration key, which follows the profile.
ARBITRATION_LEAF = "mavlink.injector_arbitration"


def _arbitration_for(config: Any, profile: str, running_profile: str) -> object | None:
    """The injector-arbitration change a switch to ``profile`` makes, if any.

    The same policy an install of the profile applies: a drone or a visor has a
    single MAVLink injector, so a ``true`` left by a ground station is removed
    (the config writer refuses a drone profile with it on, so the switch could
    not be saved at all otherwise); a node switching into the ground-station
    profile arbitrates between its injectors, so it is turned on. A ground
    station that stays one keeps whatever the operator set.
    """
    current = bool(getattr(config.mavlink, "injector_arbitration", False))
    if profile in ("drone", "visor") and current:
        return REMOVE
    if profile == "ground_station" and running_profile != profile and not current:
        return True
    return None


def apply_profile(
    runtime: Any,
    *,
    profile: str,
    ground_role: str | None = None,
    auto_restart: bool = False,
    dispatch: bool = True,
) -> SetupActionResult:
    """Persist the operator's profile choice to ``config.agent.profile``.

    When the operator picks ``ground_station``, ``ground_role`` selects
    the distributed-RX role on ``config.ground_station.role``. The role
    is ignored for the drone profile.

    On a profile change the per-profile completion markers (skipped
    steps that no longer apply) are intentionally left alone. The wizard
    re-derives every step's state from the live config, so a stale skip
    flag for the now-hidden step does no harm.

    ``restart_required`` compares against the profile the node is running
    (``auto`` resolved), not the literal config value. When ``auto_restart``
    is true and a restart is required, apply it at once
    (:func:`dispatch_profile_restart`: the unit switch for a profile change, a
    supervisor restart for a role change), non-blocking, so the route response
    lands before the agent goes down. ``dispatch=False`` leaves that to the
    caller, which the batch apply does once every section has succeeded.
    Without ``auto_restart`` the message says how to apply the change.
    """
    if profile not in WIZARD_PROFILES:
        return SetupActionResult(
            ok=False,
            message="profile must be 'drone', 'ground_station' or 'visor'",
        )

    if profile == "ground_station":
        role = ground_role or "direct"
        if role not in ("direct", "relay", "receiver"):
            return SetupActionResult(
                ok=False,
                message="ground_role must be 'direct', 'relay', or 'receiver'",
            )
    else:
        role = None

    config = runtime.config
    previous_profile = str(getattr(config.agent, "profile", "") or "")
    previous_role = str(getattr(config.ground_station, "role", "") or "")
    running_profile = _effective_profile(config)

    values: dict[str, object] = {}
    if previous_profile != profile:
        values["agent.profile"] = profile
    if profile == "ground_station" and previous_role != role:
        values["ground_station.role"] = role
    arbitration = _arbitration_for(config, profile, running_profile)
    if arbitration is not None:
        values[ARBITRATION_LEAF] = arbitration
    failed = persist_config(runtime, values, what="Profile")
    if failed is not None:
        return failed

    changed = bool(values)
    data: dict[str, object] = {
        "profile": profile,
        "ground_role": role or "",
        "changed": changed,
    }
    if running_profile != profile:
        # The unit set changes with the profile, not only the services'
        # behaviour; a role change alone is a plain restart.
        data["restart_required"] = True
        data["profile_switch"] = True
    elif profile == "ground_station" and previous_role != role:
        data["restart_required"] = True

    # Advisory: hostname carries a strong signal about expected
    # profile (e.g., `gs-example` should be a ground station). When
    # the chosen profile contradicts the hostname-derived expectation
    # the wizard still applies the choice — operators do reconfigure
    # — but surfaces an inline nudge so the swap is intentional. No
    # advisory when the hostname carries no signal.
    #
    # Fire only on the FIRST explicit choice (previous_profile is
    # empty or "auto"). Once the operator has set the profile to a
    # concrete value, subsequent re-applies are deliberate and the
    # advisory becomes noise — re-running install.sh --upgrade
    # would otherwise re-show the nudge every time on bench rigs
    # whose hostname/profile pairing is intentional.
    is_first_explicit_choice = previous_profile in ("", "auto")
    suggested = _hostname_suggested_profile()
    if is_first_explicit_choice and suggested is not None and suggested != profile:
        try:
            hostname = socket.gethostname()
        except OSError:
            hostname = ""
        data["advisory"] = {
            "code": "profile_hostname_mismatch",
            "hostname": hostname,
            "hostname_suggests": suggested,
            "chosen": profile,
            "message": (
                f"Hostname '{hostname}' suggests profile '{suggested}', "
                f"but you picked '{profile}'. Confirm this is intentional."
            ),
        }

    if profile == "ground_station":
        message = f"Profile set to ground station ({role})."
    else:
        message = f"Profile set to {profile}."

    if auto_restart and data.get("restart_required"):
        if dispatch:
            message += dispatch_profile_restart(data)
    elif data.get("profile_switch"):
        # A plain restart leaves the old profile's services enabled, so the
        # advice names the switch itself.
        message += (
            " Apply again with restart on, or run "
            "`sudo /opt/ados/bin/ados-supervisor switch-profile` on the node."
        )
    elif data.get("restart_required"):
        message += " Restart the agent to apply."

    return SetupActionResult(ok=True, message=message, data=data)


def dispatch_profile_restart(data: dict[str, object]) -> str:
    """Apply a profile or role change to the running node; record the outcome in ``data``.

    A profile change runs the unit switch (:func:`dispatch_profile_switch`);
    a ground-station role change on the same profile restarts the supervisor.
    Returns the sentence to append to the operator-facing message.
    """
    if data.get("profile_switch"):
        ok_restart, restart_msg = dispatch_profile_switch()
    else:
        ok_restart, restart_msg = _restart_supervisor()
    data["auto_restart_attempted"] = True
    data["auto_restart_ok"] = ok_restart
    data["auto_restart_message"] = restart_msg
    if ok_restart:
        return " Restarting agent."
    return f" Restart failed: {restart_msg}."
