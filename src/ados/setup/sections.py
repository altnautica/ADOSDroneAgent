"""Setup-wizard apply for the UI and WFB radio sections.

The UI section is a config write the display service picks up on its next
paint. The WFB section retunes the radio live through the native control
surface's routes and writes the config-only leaves for the next restart;
:func:`restore_live_radio` puts the radio back when a batch is undone.
"""

from __future__ import annotations

import time
from collections.abc import Mapping
from typing import Any

import httpx

from ados.core.paths import ADOS_RUN_DIR
from ados.setup._persist import persist_config
from ados.setup.models import SetupActionResult, UiApplyRequest, WfbApplyRequest

#: The native control surface's trusted on-box socket.
CONTROL_SOCK = ADOS_RUN_DIR / "control.sock"
_NATIVE_TIMEOUT_S = 10.0

#: The live radio settings, in the order they are applied: field name to
#: ``(method, route, success status)`` on the native control surface.
_LIVE_ROUTES: dict[str, tuple[str, str, int]] = {
    "channel": ("POST", "/api/wfb/channel", 202),
    "tx_power_dbm": ("PUT", "/api/wfb/tx-power", 200),
}
#: The native route's answer when the radio took a request and stayed silent,
#: so the change may still have happened.
_UNANSWERED = 504
#: A hop takes a 3 s countdown and a retune, and the radio serves the next
#: request only after it.
_HOP_SETTLE_S = 4.0


def apply_ui(
    runtime: Any,
    request: UiApplyRequest | None,
) -> SetupActionResult:
    """Persist a UI section update onto ``runtime.config.ui``.

    The native display service reads the active palette on every render
    tick, so a theme flip takes effect on the next paint without a
    service restart.

    Returns ``ok=True`` even when the request is empty so the batch
    apply route can iterate sections without special-casing absent
    payloads.
    """
    if request is None:
        return SetupActionResult(
            ok=True,
            message="No UI changes requested.",
            data={"changed": False},
        )

    config = runtime.config
    ui = getattr(config, "ui", None)
    if ui is None:
        return SetupActionResult(
            ok=False,
            message="UI configuration is not available on this agent.",
        )

    values: dict[str, object] = {}
    theme = str(ui.theme)

    if request.theme is not None:
        new_theme = str(request.theme)
        if new_theme not in ("dark", "light"):
            return SetupActionResult(
                ok=False,
                message="theme must be 'dark' or 'light'.",
            )
        if theme != new_theme:
            values["ui.theme"] = new_theme
            theme = new_theme

    failed = persist_config(runtime, values, what="UI settings")
    if failed is not None:
        return failed

    changed_fields = [path.rsplit(".", 1)[-1] for path in values]
    data: dict[str, object] = {
        "changed": bool(changed_fields),
        "fields": changed_fields,
        "theme": theme,
    }
    if changed_fields:
        message = f"UI updated ({', '.join(changed_fields)})."
    else:
        message = "No UI changes detected."
    return SetupActionResult(ok=True, message=message, data=data)


def _native_call(
    client: httpx.Client, method: str, path: str, body: dict[str, object] | None = None
) -> tuple[int, object]:
    """One request to the native control surface: ``(status, decoded body)``."""
    try:
        resp = client.request(method, path, json=body)
    except httpx.ReadTimeout as exc:
        return _UNANSWERED, {"detail": f"control surface did not answer: {exc}"}
    except httpx.HTTPError as exc:
        return 503, {"detail": f"control surface unreachable: {exc}"}
    try:
        return resp.status_code, resp.json()
    except ValueError:
        return resp.status_code, resp.text


def _control_transport() -> httpx.BaseTransport:
    """The transport to the native control surface's on-box socket."""
    return httpx.HTTPTransport(uds=str(CONTROL_SOCK))


def _native_client() -> httpx.Client:
    return httpx.Client(
        transport=_control_transport(),
        base_url="http://ados-control",
        timeout=_NATIVE_TIMEOUT_S,
    )


def _operating_channel(client: httpx.Client, configured: int) -> int:
    """The channel the radio is on now: a hop leaves the configured one behind.

    The configured channel when the radio does not say."""
    _, status = _native_call(client, "GET", "/api/wfb")
    live = status.get("operating_channel") if isinstance(status, dict) else None
    return live if isinstance(live, int) and live > 0 else configured


def radio_changes(data: Mapping[str, Any]) -> list[str]:
    """The live radio settings a WFB section's ``data`` says the radio took, or
    may have taken."""
    native = data.get("native") or {}
    return [
        field
        for field, (_, _, success) in _LIVE_ROUTES.items()
        if field in native and native[field]["status"] in (success, _UNANSWERED)
    ]


def restore_live_radio(data: Mapping[str, Any], *, force: bool, applied_s_ago: float) -> str | None:
    """Undo the live radio changes a WFB section's ``data`` records.

    Every setting in :func:`radio_changes` is set back to ``data["previous"]``
    through the route that changed it. ``applied_s_ago`` is how long ago the
    section ran. Returns why the radio is not back where it was, or ``None``
    when every setting was put back.
    """
    changed = radio_changes(data)
    if not changed:
        return None
    if "channel" in changed:
        time.sleep(max(0.0, _HOP_SETTLE_S - applied_s_ago))
    problems: list[str] = []
    with _native_client() as client:
        for field in reversed(changed):
            method, path, success = _LIVE_ROUTES[field]
            body = {field: data["previous"][field], "force": force}
            status, answer = _native_call(client, method, path, body)
            if status != success:
                problems.append(f"{field} not restored ({status}): {answer}")
    return "; ".join(problems) or None


def apply_wfb(
    runtime: Any,
    request: WfbApplyRequest | None,
    *,
    force: bool = False,
) -> SetupActionResult:
    """Apply a WFB radio slice.

    ``channel`` and ``tx_power_dbm`` go through the native routes over the
    control socket (``POST /api/wfb/channel``, ``PUT /api/wfb/tx-power``), so
    the radio is retuned live and the native validation, armed interlock and
    persistence apply; their answers are returned under ``data["native"]`` and
    what the radio was set to before under ``data["previous"]``, also when a
    later step of the section fails.
    ``force`` is the caller's armed override, which the native routes judge.
    ``mcs_index`` and ``topology`` have no native route and are written to
    config; they take effect on a restart (``data["restart_required"]``).
    """
    if request is None:
        return SetupActionResult(
            ok=True,
            message="No WFB changes requested.",
            data={"changed": False},
        )

    config = runtime.config
    video = getattr(config, "video", None)
    wfb = getattr(video, "wfb", None) if video is not None else None
    if wfb is None:
        return SetupActionResult(
            ok=False,
            message="WFB configuration is not available on this agent.",
        )

    # Validate the config-only leaves before any live change.
    values: dict[str, object] = {}
    if request.mcs_index is not None:
        new_mcs = int(request.mcs_index)
        if new_mcs < 0 or new_mcs > 7:
            return SetupActionResult(ok=False, message=f"mcs_index must be 0..7, got {new_mcs}")
        if int(getattr(wfb, "mcs_index", 0)) != new_mcs:
            values["video.wfb.mcs_index"] = new_mcs
    if request.topology is not None:
        new_topo = str(request.topology)
        if new_topo not in ("host_vbus", "powered_hub", "external_5v"):
            return SetupActionResult(
                ok=False,
                message=(
                    "topology must be one of host_vbus / powered_hub / "
                    f"external_5v, got {new_topo}"
                ),
            )
        if str(getattr(wfb, "topology", "")) != new_topo:
            values["video.wfb.topology"] = new_topo

    configured = {field: int(getattr(wfb, field, 0)) for field in _LIVE_ROUTES}
    wanted = {
        field: int(value)
        for field in _LIVE_ROUTES
        if (value := getattr(request, field)) is not None and int(value) != configured[field]
    }

    data: dict[str, object] = {}
    changed_fields: list[str] = []
    if wanted:
        native: dict[str, object] = {}
        previous = {field: configured[field] for field in wanted}
        data.update(native=native, previous=previous, fields=changed_fields)
        with _native_client() as client:
            if "channel" in wanted:
                previous["channel"] = _operating_channel(client, configured["channel"])
            for field, value in wanted.items():
                method, path, success = _LIVE_ROUTES[field]
                status, answer = _native_call(client, method, path, {field: value, "force": force})
                native[field] = {"status": status, "body": answer}
                if status != success:
                    return SetupActionResult(
                        ok=False,
                        message=f"WFB {field} refused ({status}): {answer}",
                        data=data,
                    )
                changed_fields.append(field)

    failed = persist_config(runtime, values, what="WFB settings")
    if failed is not None:
        return SetupActionResult(ok=False, message=failed.message, data=data)
    changed_fields += [path.rsplit(".", 1)[-1] for path in values]

    data.update(changed=bool(changed_fields), fields=changed_fields)
    if values:
        data["restart_required"] = True
    if changed_fields:
        message = f"WFB updated ({', '.join(changed_fields)})."
    else:
        message = "No WFB changes detected."
    return SetupActionResult(ok=True, message=message, data=data)
