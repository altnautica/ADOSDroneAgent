"""Setup-wizard apply for the UI and WFB radio sections.

The UI section is a config write the display service picks up on its next
paint. The WFB section retunes the radio live through the native control
surface's routes and writes the config-only leaves for the next restart.
"""

from __future__ import annotations

from typing import Any

import httpx

from ados.core.paths import ADOS_RUN_DIR
from ados.setup._persist import persist_config
from ados.setup.models import SetupActionResult, UiApplyRequest, WfbApplyRequest

#: The native control surface's trusted on-box socket.
CONTROL_SOCK = ADOS_RUN_DIR / "control.sock"
_NATIVE_TIMEOUT_S = 10.0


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
    client: httpx.Client, method: str, path: str, body: dict[str, object]
) -> tuple[int, object]:
    """One request to the native control surface: ``(status, decoded body)``."""
    try:
        resp = client.request(method, path, json=body)
    except httpx.HTTPError as exc:
        return 503, {"detail": f"control surface unreachable: {exc}"}
    try:
        return resp.status_code, resp.json()
    except ValueError:
        return resp.status_code, resp.text


def _control_transport() -> httpx.BaseTransport:
    """The transport to the native control surface's on-box socket."""
    return httpx.HTTPTransport(uds=str(CONTROL_SOCK))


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
    persistence apply; their answers are returned under ``data["native"]``.
    ``force`` is the caller's armed override, already checked by the caller.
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

    calls: list[tuple[str, str, str, dict[str, object], int]] = []
    if request.channel is not None and int(getattr(wfb, "channel", 0)) != int(request.channel):
        body: dict[str, object] = {"channel": int(request.channel), "force": force}
        calls.append(("channel", "POST", "/api/wfb/channel", body, 202))
    if request.tx_power_dbm is not None and int(getattr(wfb, "tx_power_dbm", 0)) != int(
        request.tx_power_dbm
    ):
        body = {"tx_power_dbm": int(request.tx_power_dbm), "force": force}
        calls.append(("tx_power_dbm", "PUT", "/api/wfb/tx-power", body, 200))

    native: dict[str, object] = {}
    changed_fields: list[str] = []
    if calls:
        with httpx.Client(
            transport=_control_transport(),
            base_url="http://ados-control",
            timeout=_NATIVE_TIMEOUT_S,
        ) as client:
            for field_name, method, path, body, expected in calls:
                status, answer = _native_call(client, method, path, body)
                native[field_name] = {"status": status, "body": answer}
                if status != expected:
                    return SetupActionResult(
                        ok=False,
                        message=f"WFB {field_name} refused ({status}): {answer}",
                        data={"native": native, "fields": changed_fields},
                    )
                changed_fields.append(field_name)

    failed = persist_config(runtime, values, what="WFB settings")
    if failed is not None:
        return failed
    changed_fields += [path.rsplit(".", 1)[-1] for path in values]

    data: dict[str, object] = {"changed": bool(changed_fields), "fields": changed_fields}
    if native:
        data["native"] = native
    if values:
        data["restart_required"] = True
    if changed_fields:
        message = f"WFB updated ({', '.join(changed_fields)})."
    else:
        message = "No WFB changes detected."
    return SetupActionResult(ok=True, message=message, data=data)
