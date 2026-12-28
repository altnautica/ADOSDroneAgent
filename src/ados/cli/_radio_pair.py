"""``ados radio pair`` subcommand tree."""

from __future__ import annotations

import json
from typing import Any

import click

from ados.cli import _agent_http, _fleet_api
from ados.cli._radio_base import radio_group

BIND_PATH = "/api/wfb/pair/local-bind"
#: The agent ends a bind nobody answers after five minutes.
BIND_TIMEOUT_S = 330.0

# ---------------------------------------------------------------------
# Pair lifecycle: status, local bind, new fleet key, unpair, auto-pair toggle.
# ---------------------------------------------------------------------


@click.group("pair", invoke_without_command=True)
@click.option(
    "--rekey",
    is_flag=True,
    help="Ground station: replace the fleet's radio key and pair one drone with the new one.",
)
@click.option("--yes", is_flag=True, help="With --rekey: do not ask.")
@click.option(
    "--json",
    "as_json",
    is_flag=True,
    help="With --rekey: output JSON. Without --yes it only lists the drones that would be cut off.",
)
@click.pass_context
def pair_group(ctx: click.Context, rekey: bool, yes: bool, as_json: bool) -> None:
    """Inspect and control WFB radio pairing.

    A ground station gives every drone it pairs the same radio key, so pairing
    one more never disturbs the others. --rekey replaces that key: every drone
    paired before loses the radio link until it holds the new one.
    """
    if ctx.invoked_subcommand is not None:
        if rekey or yes or as_json:
            raise click.UsageError(
                f"--rekey, --yes and --json do not go before '{ctx.invoked_subcommand}'."
            )
        return
    if rekey:
        _rekey(yes, as_json)
    elif yes or as_json:
        raise click.UsageError("--yes and --json need --rekey here.")
    else:
        click.echo(ctx.get_help())


def _rekey(yes: bool, as_json: bool) -> None:
    # Read first: a fleet that cannot be listed is not cut off blindly.
    members = _fleet_api.rows(_fleet_api.fleet_document(), "members")
    report: dict[str, Any] = {
        "rekeyed": False,
        "strands": [{k: m.get(k) for k in ("slot", "device_id", "name")} for m in members],
    }
    if not as_json:
        if members:
            click.echo("These drones lose the radio link until they hold the new key:")
            for m in members:
                click.echo(f"  {_fleet_api.label(m)}")
        else:
            click.echo("No drone is registered, so none is cut off.")
    if not yes:
        if as_json:
            _fleet_api.echo_json(report)
            click.echo("Nothing was changed. Add --yes to replace the key.", err=True)
            raise click.exceptions.Exit(code=2)
        click.confirm("Replace the fleet's radio key?", abort=True, default=False)
    if not as_json:
        click.echo("Waiting for a drone in pairing mode...")
    session = _fleet_api.station_call(
        "POST", BIND_PATH, json_body={"role": "gs", "rekey": True}, timeout=BIND_TIMEOUT_S
    )
    report["rekeyed"] = session.get("state") == "paired"
    if as_json:
        _fleet_api.echo_json({**report, "session": session})
    elif report["rekeyed"]:
        click.echo(click.style("The fleet has a new radio key.", fg="green"))
        click.echo(f"  fingerprint   {session.get('fingerprint')}")
        click.echo(
            "Drones on the hotspot receive it by themselves within a few minutes, once "
            "disarmed. Pair the others again with: ados radio pair local"
        )
    if not report["rekeyed"]:
        raise click.ClickException(
            f"No drone was paired ({session.get('error') or session.get('state')}). "
            "The fleet keeps the key it had."
        )


radio_group.add_command(pair_group)


def _print_pair_status(data: dict[str, Any]) -> None:
    paired = bool(data.get("paired"))
    state = (
        "Paired"
        if paired
        else "Ready, no drone yet"
        if data.get("awaiting_drone")
        else "Not paired"
    )
    click.echo(click.style(f"Pair state: {state}", bold=True))
    click.echo(f"  Role            {data.get('role') or '—'}")
    click.echo(f"  Peer device-id  {data.get('paired_with_device_id') or '—'}")
    click.echo(f"  Paired at       {data.get('paired_at') or '—'}")
    click.echo(f"  Fingerprint     {data.get('fingerprint') or '—'}")
    click.echo(
        f"  Auto-pair       "
        f"{'armed' if data.get('auto_pair_enabled') else 'disabled'}"
    )


@pair_group.command("status", help="Print pair state for this rig.")
@click.option("--json", "as_json", is_flag=True)
def pair_status(as_json: bool) -> None:
    _, body = _agent_http.request("GET", "/api/wfb/pair")
    if as_json:
        click.echo(json.dumps(body, indent=2, sort_keys=True))
    else:
        _print_pair_status(body)


@pair_group.command(
    "local",
    help=(
        "Open a local-radio bind window and pair with the rig on the other "
        "side. A ground station gives the drone the fleet key it already "
        "holds, so its other drones stay connected. Returns when the pairing "
        "ends."
    ),
)
@click.option(
    "--role",
    type=click.Choice(["drone", "gs"]),
    default=None,
    help="Override the inferred profile role.",
)
@click.option(
    "--peer-device-id",
    "peer_device_id",
    default=None,
    help="Optional peer device-id to persist alongside pair state.",
)
def pair_local(role: str | None, peer_device_id: str | None) -> None:
    payload: dict[str, Any] = {}
    if role is not None:
        payload["role"] = role
    if peer_device_id is not None:
        payload["peer_device_id"] = peer_device_id
    code, body = _agent_http.request(
        "POST",
        BIND_PATH,
        json_body=payload,
        check=False,
        timeout=BIND_TIMEOUT_S,
    )
    if code == 409:
        click.echo(
            click.style("A bind session is already in progress.", fg="yellow")
        )
        raise click.exceptions.Exit(code=2)
    if code >= 400:
        click.echo(click.style(f"Bind failed: HTTP {code}: {body}", fg="red"))
        raise click.exceptions.Exit(code=1)

    state = body.get("state")
    if state == "paired":
        click.echo(click.style("Bind succeeded.", fg="green"))
        click.echo(f"  fingerprint   {body.get('fingerprint')}")
        click.echo(f"  finished_at   {body.get('finished_at')}")
    else:
        click.echo(
            click.style(
                f"Bind ended in state '{state}': {body.get('error') or '—'}",
                fg="red",
            )
        )
        raise click.exceptions.Exit(code=1)


@pair_group.command("unpair", help="Wipe pair keys and clear pair state.")
@click.option("--yes", is_flag=True, help="Skip the confirmation prompt.")
def pair_unpair(yes: bool) -> None:
    if not yes:
        click.confirm(
            "Wipe wfb-ng key files and clear pair state?",
            abort=True,
            default=False,
        )
    _, body = _agent_http.request("POST", "/api/wfb/pair/unpair")
    click.echo("Unpaired.")
    if isinstance(body, dict) and body.get("role"):
        click.echo(f"  role  {body['role']}")


@pair_group.group("auto", help="Toggle auto-pair on first boot.")
def pair_auto_group() -> None:
    pass


@pair_auto_group.command("on", help="Re-arm auto-pair (only when unpaired).")
def pair_auto_on() -> None:
    code, body = _agent_http.request(
        "PUT",
        "/api/wfb/pair/auto-pair",
        json_body={"enabled": True},
        check=False,
    )
    if code >= 400:
        click.echo(click.style(f"Failed: HTTP {code}: {body}", fg="red"))
        raise click.exceptions.Exit(code=1)
    if body.get("rearm_blocked"):
        click.echo(
            click.style(
                "Cannot re-arm auto-pair while paired. "
                "Run `ados radio pair unpair` first.",
                fg="yellow",
            )
        )
        raise click.exceptions.Exit(code=2)
    click.echo("Auto-pair armed.")


@pair_auto_group.command("off", help="Disable auto-pair.")
def pair_auto_off() -> None:
    _agent_http.request(
        "PUT",
        "/api/wfb/pair/auto-pair",
        json_body={"enabled": False},
        check=False,
    )
    click.echo("Auto-pair disabled.")
