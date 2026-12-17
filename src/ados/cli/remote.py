"""``ados remote``: reach this node from anywhere over the operator's tailnet.

``ados remote tailscale`` drives Tailscale on the node through the control
surface's remote-access routes: show its state, install it, log the node in
(printing the login link, or with an auth key), publish the node over HTTPS on
the tailnet or stop, and log it out.
"""

from __future__ import annotations

import json
import time
from typing import Any

import click

from ados.cli import _agent_http

_BASE = "/api/remote-access/tailscale"

#: Where an operator turns on HTTPS certificates for their tailnet.
HTTPS_ADMIN_URL = "https://login.tailscale.com/admin/dns"

#: Where a tailnet admin approves a node waiting for approval.
MACHINES_URL = "https://login.tailscale.com/admin/machines"

#: How long ``install`` follows the background install before handing back.
_INSTALL_WAIT_S = 600.0
_INSTALL_POLL_S = 2.0


def tailscale_state(status: dict[str, Any]) -> str:
    """The one-word state of a ``TailscaleStatus`` body.

    ``absent`` when not installed, ``waiting_approval`` for ``NeedsMachineAuth``,
    ``running`` for ``Running``, otherwise ``needs_login`` (the mapping the
    agent's ``/api/status`` uses).
    """
    if not status.get("installed"):
        return "absent"
    backend = status.get("backend_state")
    if backend == "Running":
        return "running"
    if backend == "NeedsMachineAuth":
        return "waiting_approval"
    return "needs_login"


def status_lines(status: dict[str, Any]) -> list[str]:
    """Plain lines describing a ``TailscaleStatus`` body, for ``status``."""
    state = tailscale_state(status)
    job = status.get("install_job") or {}
    lines: list[str] = []
    if job.get("state") == "running":
        lines.append("Tailscale: installing")
    elif state == "absent":
        lines.append("Tailscale: not installed. Run: ados remote tailscale install")
        if job.get("state") == "failed":
            lines.append("  The last install failed:")
            lines.extend(f"    {line}" for line in (job.get("log_tail") or [])[-5:])
            lines.append("  Install by hand: curl -fsSL https://tailscale.com/install.sh | sh")
    elif state == "needs_login":
        lines.append("Tailscale: installed, not connected. Run: ados remote tailscale connect")
        if status.get("auth_url"):
            lines.append(f"  Approve this node in your Tailscale account: {status['auth_url']}")
    elif state == "waiting_approval":
        lines.append("Tailscale: waiting for your tailnet admin to approve this node")
        lines.append(f"  {MACHINES_URL}")
    else:
        lines.append("Tailscale: running")
        if status.get("dns_name"):
            lines.append(f"  name     {status['dns_name']}")
        ips = status.get("ips") or []
        if ips:
            lines.append(f"  address  {ips[0]}")
        serve = status.get("serve") or {}
        if serve.get("enabled") and serve.get("url"):
            lines.append(f"  https    {serve['url']}")
        elif status.get("https_available"):
            lines.append("  https    off. Run: ados remote tailscale https on")
        else:
            lines.append(f"  https    off; enable HTTPS certificates at {HTTPS_ADMIN_URL}")
    if status.get("version"):
        lines.append(f"  version  {status['version']}")
    return lines


def _get_status() -> dict[str, Any]:
    _code, body = _agent_http.request("GET", _BASE)
    return body


def _post(path: str, body: dict[str, Any] | None = None) -> tuple[int, dict[str, Any]]:
    return _agent_http.request("POST", f"{_BASE}/{path}", json_body=body, check=False)


def _fail(code: int, body: dict[str, Any], what: str) -> None:
    error = body.get("error")
    if error == "already_installed":
        raise click.ClickException("Tailscale is already installed on this node.")
    if error == "not_installed":
        raise click.ClickException(
            "Tailscale is not installed. Run: ados remote tailscale install"
        )
    if error == "https_not_enabled_in_tailnet":
        raise click.ClickException(
            "HTTPS certificates are off in your tailnet. Enable them at "
            f"{body.get('admin_url') or HTTPS_ADMIN_URL}, then run this again."
        )
    detail = body.get("detail") or error or json.dumps(body)
    raise click.ClickException(f"{what} failed ({code}): {str(detail)[:160]}")


def _echo_status(status: dict[str, Any]) -> None:
    for line in status_lines(status):
        click.echo(line)


@click.group("remote", help="Reach this node from anywhere over your tailnet.")
def remote_group() -> None:
    pass


@remote_group.group("tailscale", help="Tailscale on this node.")
def tailscale_group() -> None:
    pass


@tailscale_group.command("status")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def ts_status(as_json: bool) -> None:
    """Show Tailscale's state on this node."""
    status = _get_status()
    if as_json:
        click.echo(json.dumps(status, indent=2))
        return
    _echo_status(status)


@tailscale_group.command("install")
def ts_install() -> None:
    """Install Tailscale with its official install script."""
    code, body = _post("install")
    if code >= 400:
        _fail(code, body, "Install")
    click.echo("Installing Tailscale…")
    deadline = time.monotonic() + _INSTALL_WAIT_S
    status = body
    while time.monotonic() < deadline:
        if (status.get("install_job") or {}).get("state") != "running":
            break
        time.sleep(_INSTALL_POLL_S)
        status = _get_status()
    _echo_status(status)
    if tailscale_state(status) == "absent":
        raise SystemExit(1)


@tailscale_group.command("connect")
@click.option(
    "--auth-key",
    envvar="ADOS_TAILSCALE_AUTH_KEY",
    default=None,
    help="Log in with this auth key instead of a login link "
    "(or set ADOS_TAILSCALE_AUTH_KEY). Never echoed.",
)
def ts_connect(auth_key: str | None) -> None:
    """Log this node in to your tailnet."""
    payload: dict[str, Any] = {}
    if auth_key and auth_key.strip():
        payload["auth_key"] = auth_key.strip()
    code, body = _post("connect", payload)
    if code >= 400:
        _fail(code, body, "Connect")
    auth_url = body.get("auth_url")
    if auth_url:
        click.echo("Approve this node in your Tailscale account:")
        click.echo(f"  {auth_url}")
        return
    _echo_status(body.get("status") or {})


@tailscale_group.command("https")
@click.argument("state", type=click.Choice(["on", "off"]))
@click.option("--yes", "-y", is_flag=True, help="Do not ask before stopping.")
def ts_https(state: str, yes: bool) -> None:
    """Publish this node over HTTPS on the tailnet (on), or stop (off)."""
    enabled = state == "on"
    if not enabled and not yes:
        click.confirm(
            "Stop publishing? If you are connected through Tailscale you will lose "
            "this connection.",
            abort=True,
        )
    code, body = _post("https", {"enabled": enabled})
    if code >= 400:
        _fail(code, body, "HTTPS publish")
    _echo_status(body)


@tailscale_group.command("logout")
@click.option("--yes", "-y", is_flag=True, help="Do not ask first.")
def ts_logout(yes: bool) -> None:
    """Log this node out of the tailnet."""
    if not yes:
        click.confirm(
            "Disconnect from Tailscale? Mission Control loses remote access to this node.",
            abort=True,
        )
    code, body = _post("logout")
    if code >= 400:
        _fail(code, body, "Logout")
    _echo_status(body)


def remote_access_summary(native: dict[str, Any] | None, cloudflare_status: str) -> str:
    """The ``ados status`` remote-access line.

    ``native`` is the ``remote_access`` field of ``GET /api/status``; ``cloudflare_status`` the
    tunnel status from the setup summary. Reads e.g. ``tailscale running
    https://drone-1.example-tailnet.ts.net``, ``cloudflare running``, both
    joined by `` / ``, or ``off``.
    """
    parts: list[str] = []
    ts = (native or {}).get("tailscale") or {}
    state = ts.get("state")
    if state == "running":
        parts.append(f"tailscale running {ts.get('url') or '(HTTPS off)'}")
    elif state == "waiting_approval":
        parts.append("tailscale waiting for approval")
    elif state == "needs_login":
        parts.append("tailscale not connected")
    cf = (native or {}).get("cloudflare") or {}
    if cf.get("enabled") or cloudflare_status not in ("", "disabled", "unknown"):
        parts.append(f"cloudflare {cloudflare_status or 'enabled'}")
    return " / ".join(parts) or "off"


__all__ = ["remote_group", "remote_access_summary", "status_lines", "tailscale_state"]
