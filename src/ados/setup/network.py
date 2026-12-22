"""Network section setters for the batch-apply route.

The section has two halves with different owners:

* :func:`apply_network` checks the request and persists the hotspot switch to
  ``/etc/ados/config.yaml``. The ground-station hostapd service reads
  ``network.hotspot.enabled`` at start, so it applies on the next start.
* :func:`join_wifi` asks the network daemon to join a WiFi network, through the
  same ``wifi_join`` command the ``/network/client/join`` route sends. The
  daemon and NetworkManager own the stored connection; the agent config never
  holds the credentials.

A failure is surfaced (``ok=False``), never swallowed. Each field is optional
and a ``None`` payload short-circuits to a no-op success so the apply route
can pass through sections the caller did not modify.
"""

from __future__ import annotations

import json
import socket
import time
from typing import Any

from ados.core._paths_generated import WIFI_CMD_SOCK, run_dir
from ados.setup._persist import persist_config
from ados.setup.models import NetworkApplyRequest, SetupActionResult

# Below the 30 s the front gives this route to answer, so a slow join is
# reported in the section instead of as a gateway timeout.
_JOIN_TIMEOUT_S = 25.0
_MAX_REPLY_BYTES = 64 * 1024

_JOIN_REFUSALS = {
    "station_busy_ap_active": "the WiFi adapter is running the access point",
    "station_locked": "another process is using the WiFi adapter",
    "station_is_wfb_radio": "the WiFi adapter is the long-range radio",
    "no_station_interface": "no onboard WiFi adapter was found",
}


def apply_network(
    runtime: Any,
    request: NetworkApplyRequest | None,
) -> SetupActionResult:
    """Validate the section and persist its config-backed half.

    Returns ``ok=True`` even when the request is empty so the batch apply
    route can iterate sections without special-casing absent payloads.
    A save failure returns ``ok=False``.
    """
    if request is None:
        return SetupActionResult(
            ok=True,
            message="No network changes requested.",
            data={"changed": False},
        )

    if request.wifi_ssid is not None and not request.wifi_ssid.strip():
        return SetupActionResult(ok=False, message="The WiFi network name is empty.")
    if request.wifi_password is not None and request.wifi_ssid is None:
        return SetupActionResult(
            ok=False, message="A WiFi password needs the network name it belongs to."
        )

    values: dict[str, object] = {}
    changed_fields: list[str] = []
    if request.hotspot_enabled is not None:
        flag = bool(request.hotspot_enabled)
        if runtime.config.network.hotspot.enabled != flag:
            values["network.hotspot.enabled"] = flag
            changed_fields.append("hotspot_enabled")

    failed = persist_config(runtime, values, what="Network settings")
    if failed is not None:
        return failed

    if changed_fields:
        message = (
            f"Network updated ({', '.join(changed_fields)}); "
            "applies on the next network service restart."
        )
    else:
        message = "No network changes detected."
    return SetupActionResult(
        ok=True,
        message=message,
        data={"changed": bool(changed_fields), "fields": changed_fields},
    )


def join_wifi(request: NetworkApplyRequest) -> SetupActionResult:
    """Join ``request.wifi_ssid`` through the network daemon.

    The access point is never stopped to do so: a node serving one refuses,
    and the operator turns it off first. The password is never echoed back.
    """
    ssid = str(request.wifi_ssid or "").strip()
    command: dict[str, object] = {
        "op": "wifi_join",
        "ssid": ssid,
        "passphrase": request.wifi_password or None,
        "force": False,
    }
    try:
        reply = _wifi_command(command)
    except TimeoutError:
        return SetupActionResult(
            ok=False,
            message=(
                f"Joining {ssid} is taking longer than {_JOIN_TIMEOUT_S:.0f} s; "
                "check the WiFi status before trying again."
            ),
        )
    except (OSError, ValueError) as exc:
        return SetupActionResult(
            ok=False, message=f"Could not join {ssid}: the network service did not answer ({exc})."
        )
    if reply.get("ok") is False or reply.get("joined") is not True:
        reason = str(reply.get("error") or "the network service gave no reason")
        return SetupActionResult(
            ok=False,
            message=f"Could not join {ssid}: {_JOIN_REFUSALS.get(reason, reason)}.",
            data={"error": reason},
        )
    return SetupActionResult(
        ok=True,
        message=f"Joined {ssid}.",
        data={"joined": True, "ip": reply.get("ip")},
    )


def _wifi_command(command: dict[str, object]) -> dict[str, Any]:
    """One JSON-line round trip on the network daemon's command socket.

    Raises ``OSError`` when the socket is absent or silent past the deadline and
    ``ValueError`` when the reply is not a JSON object.
    """
    deadline = time.monotonic() + _JOIN_TIMEOUT_S
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(_JOIN_TIMEOUT_S)
        sock.connect(str(run_dir() / WIFI_CMD_SOCK))
        sock.sendall(json.dumps(command).encode() + b"\n")
        reply = b""
        while b"\n" not in reply:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("timed out")
            if len(reply) > _MAX_REPLY_BYTES:
                raise ValueError("oversized reply")
            sock.settimeout(remaining)
            chunk = sock.recv(4096)
            if not chunk:
                break
            reply += chunk
    parsed = json.loads(reply.split(b"\n", 1)[0])
    if not isinstance(parsed, dict):
        raise ValueError("unexpected reply")
    return parsed
