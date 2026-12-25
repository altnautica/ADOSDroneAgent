"""Batch-apply route + per-section dispatch + snapshot/rollback."""

from __future__ import annotations

import asyncio
import time
from dataclasses import dataclass, field
from typing import Any

from fastapi import APIRouter

from ados.api.deps import get_agent_app
from ados.core.config.writer import REMOVE
from ados.setup import display_install
from ados.setup._regulatory import apply_regulatory
from ados.setup.advanced import apply_advanced, read_board_override, write_board_override
from ados.setup.models import SetupActionResult
from ados.setup.network import apply_network, join_wifi
from ados.setup.profile import (
    ARBITRATION_LEAF,
    apply_profile,
    dispatch_profile_restart,
)
from ados.setup.sections import apply_ui, apply_wfb, radio_changes, restore_live_radio

from ._common import log
from ._models import ApplyRequest, ApplyResponse, ApplyResultSection

router = APIRouter()


@dataclass
class _Applied:
    """One section that ran, and what undoing it takes."""

    name: str
    #: The config leaves and side files as they read before it ran.
    snapshot: dict[str, object]
    #: What the section reported (a WFB section: its live radio calls).
    data: dict[str, Any] = field(default_factory=dict)
    #: When it finished, on the monotonic clock.
    at: float = field(default_factory=time.monotonic)


# The config leaves each section writes. A rollback restores exactly these, as
# they read before the section ran, in one write.
_SECTION_LEAVES: dict[str, tuple[str, ...]] = {
    "profile": ("agent.profile", "ground_station.role", ARBITRATION_LEAF),
    "network": ("network.hotspot.enabled",),
    "ui": ("ui.theme",),
    "wfb": (
        "video.wfb.channel",
        "video.wfb.tx_power_dbm",
        "video.wfb.mcs_index",
        "video.wfb.topology",
    ),
    "regulatory": (
        "network.regulatory.mode",
        "network.regulatory.region",
        "network.regulatory.ack_operator",
        "network.regulatory.ack_at",
    ),
    "advanced": ("logging.level",),
}


@router.post("/apply", response_model=ApplyResponse)
async def batch_apply_settings(request: ApplyRequest, force: bool = False) -> ApplyResponse:
    """Apply a batch settings delta in one shot.

    Iterates the present sections in a fixed dependency order, calls each
    per-section setter, and undoes the applied sections if a later section
    fails. Returns a structured per-section result so the UI can show
    partial-success cleanly.

    Every section a rollback can undo runs before anything it cannot: the WiFi
    join (reported as its own ``wifi`` section) and then the display install (a
    root job), and the profile's supervisor restart is dispatched only after
    every section succeeded. The radio is retuned last of the ones that can be
    undone, so another section's refusal never moves the link. A rollback
    restores the config, the board override and the live radio; what it could
    not restore is named in ``rollback_failed``.

    The control surface in front of this API refuses the link-dropping sections
    while the vehicle is armed. ``force`` (body or query) is its override, passed
    on to the native radio routes.
    """
    runtime = get_agent_app()
    forced = request.force or force

    sections: dict[str, ApplyResultSection] = {}
    completed: list[_Applied] = []
    rolled_back: list[str] = []
    rollback_failed: dict[str, str] = {}

    network = request.network
    wants_wifi = network is not None and network.wifi_ssid is not None

    order: list[tuple[str, object]] = [
        ("profile", request.profile),
        ("network", request.network),
        ("ui", request.ui),
        ("regulatory", request.regulatory),
        ("advanced", request.advanced),
        ("wfb", request.wfb),
        ("wifi", network if wants_wifi else None),
        ("display", request.display),
    ]

    overall_ok = True
    for name, payload in order:
        if payload is None:
            continue
        snapshot = await asyncio.to_thread(_capture_section_snapshot, runtime, name)
        try:
            result = await _apply_single_section(runtime, name, payload, forced)
        except Exception as exc:  # noqa: BLE001 (never raise 500 from /apply)
            log.warning("apply_section_raised", section=name, error=str(exc))
            result = SetupActionResult(
                ok=False,
                message=f"Failed to apply {name}: {exc}",
            )
        section = ApplyResultSection(
            ok=bool(result.ok),
            message=str(result.message or ""),
            data=dict(result.data or {}),
        )
        sections[name] = section
        applied = _Applied(name, snapshot, section.data)
        if section.ok:
            completed.append(applied)
            continue
        overall_ok = False
        if radio_changes(section.data):
            # The radio took part of a section that failed.
            completed.append(applied)
        rolled_back, rollback_failed = await asyncio.to_thread(
            _rollback, runtime, completed, forced
        )
        break

    profile_section = sections.get("profile")
    if (
        overall_ok
        and request.profile is not None
        and request.profile.auto_restart
        and profile_section is not None
        and profile_section.data.get("restart_required")
    ):
        profile_section.message += await asyncio.to_thread(
            dispatch_profile_restart, profile_section.data
        )

    return ApplyResponse(
        overall=overall_ok,
        sections=sections,
        rolled_back=rolled_back,
        rollback_failed=rollback_failed,
    )


async def _apply_single_section(
    runtime, name: str, payload, force: bool = False
) -> SetupActionResult:
    """Dispatch one section to its setter.

    The setters shell out and take the config lock, so they run on a worker
    thread and the residual API keeps serving meanwhile. ``force`` is the
    armed override, which the native WFB routes judge.
    """
    if name == "profile":
        # The restart is dispatched by the batch only once every section
        # succeeded; a restart cannot be rolled back. The request's own
        # auto_restart still shapes the message.
        return await asyncio.to_thread(
            lambda: apply_profile(
                runtime,
                profile=payload.profile,
                ground_role=payload.ground_role,
                auto_restart=payload.auto_restart,
                dispatch=False,
            )
        )
    if name == "network":
        return await asyncio.to_thread(apply_network, runtime, payload)
    if name == "wifi":
        return await asyncio.to_thread(join_wifi, payload)
    if name == "ui":
        return await asyncio.to_thread(apply_ui, runtime, payload)
    if name == "wfb":
        return await asyncio.to_thread(lambda: apply_wfb(runtime, payload, force=force))
    if name == "regulatory":
        return await asyncio.to_thread(apply_regulatory, runtime, payload)
    if name == "display":
        if not payload.display_id:
            return SetupActionResult(
                ok=False,
                message="display_id is required",
            )
        if payload.display_id == "none":
            try:
                display_install.write_skip_marker()
            except PermissionError as exc:
                return SetupActionResult(
                    ok=False,
                    message=(
                        "Cannot write display marker: "
                        f"{exc}"
                    ),
                )
            return SetupActionResult(
                ok=True,
                message="Display step skipped.",
                data={"display_id": "none"},
            )
        try:
            handle = await display_install.start_install(payload.display_id)
        except RuntimeError as exc:
            return SetupActionResult(ok=False, message=str(exc))
        except FileNotFoundError as exc:
            return SetupActionResult(ok=False, message=str(exc))
        return SetupActionResult(
            ok=True,
            message=f"Display install queued ({payload.display_id}).",
            data={"job_id": handle.job_id, "display_id": payload.display_id},
        )
    if name == "advanced":
        return await asyncio.to_thread(apply_advanced, runtime, payload)
    return SetupActionResult(
        ok=False,
        message=f"Unknown section: {name}",
    )


def _read_leaf(config: object, dotted: str) -> object:
    value: object = config
    for part in dotted.split("."):
        value = getattr(value, part)
    return value


def _capture_section_snapshot(runtime, name: str) -> dict[str, object]:
    """The config leaves (and side files) a section writes, as they read now.

    Used to revert that section when a later section fails. The display
    section has no undo (it starts a root install job) and runs last, so it
    is never rolled back and records an empty snapshot.
    """
    snap: dict[str, object] = {}
    leaves = _SECTION_LEAVES.get(name, ())
    if leaves:
        config = runtime.config
        for dotted in leaves:
            try:
                snap[dotted] = _read_leaf(config, dotted)
            except AttributeError as exc:
                log.warning("snapshot_failed", section=name, leaf=dotted, error=str(exc))
        # A key the file does not set reads as its default (off), and is
        # restored by removing it again rather than pinning an explicit
        # false; an explicit false the operator wrote is restored as written.
        if snap.get(ARBITRATION_LEAF) is False and _leaf_absent(runtime, ARBITRATION_LEAF):
            snap[ARBITRATION_LEAF] = REMOVE
    if name == "advanced":
        snap["__board_override__"] = read_board_override()
    return snap


def _leaf_absent(runtime: object, dotted: str) -> bool:
    """Whether the on-disk config leaves ``dotted`` unset. A runtime that
    cannot tell counts it as set, so its value is restored explicitly."""
    has = getattr(runtime, "config_has_leaf", None)
    return callable(has) and has(dotted) is False


def _rollback(
    runtime, completed: list[_Applied], force: bool
) -> tuple[list[str], dict[str, str]]:
    """Undo the sections that ran: their config leaves in one write, then the
    live radio, which is judged against the restored config.

    Returns the sections undone, newest first, and the ones that are not with
    the reason.
    """
    undoable = [a for a in completed if a.name in _SECTION_LEAVES]
    if not undoable:
        return [], {}
    failed: dict[str, str] = {}
    values = {
        dotted: value
        for a in undoable
        for dotted, value in a.snapshot.items()
        if dotted != "__board_override__"
    }
    result = runtime.write_config(values)
    if not result:
        reason = f"config not restored: {result.error}"
        failed = {a.name: reason for a in undoable}
    for a in undoable:
        if a.name == "advanced":
            try:
                write_board_override(str(a.snapshot["__board_override__"]))
            except OSError as exc:
                failed["advanced"] = f"board override not restored: {exc}"
        if a.name == "wfb":
            problem = restore_live_radio(
                a.data, force=force, applied_s_ago=time.monotonic() - a.at
            )
            if problem is not None:
                failed["wfb"] = problem
    if failed:
        log.warning("rollback_failed", sections=failed)
    return [a.name for a in reversed(undoable) if a.name not in failed], failed
