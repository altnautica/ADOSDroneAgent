"""``ados doctor``: check this node and say how to fix what is wrong.

It looks at what a node needs before it can work: programs, WiFi dongles,
country, hotspots, fleet router, video server, camera. For a stream that breaks
on a node whose checks pass, ``ados diag video`` and ``ados diag link`` follow
it hop by hop.
"""

from __future__ import annotations

import platform
from dataclasses import asdict

import click

from ados.cli import _ansi, _doctor_probe
from ados.cli._doctor_checks import run_checks, verdict
from ados.cli._fleet_api import echo_json, plain

_DOTS = {"ok": "ok", "warn": "warn", "fail": "fail", "skip": "pending"}


@click.command("doctor")
@click.option("--json", "as_json", is_flag=True, help="Output JSON for scripts.")
def doctor(as_json: bool) -> None:
    """Check this node and show how to fix what is wrong.

    Works while the agent is stopped. Exits 0 when all is well, 1 when something
    is broken and 3 when it works but needs a look.
    """
    if platform.system() != "Linux":
        raise click.ClickException("`ados doctor` checks Linux nodes. Run it on the node itself.")
    _doctor_probe.require_access()
    facts = _doctor_probe.collect()
    checks = run_checks(facts)
    code = verdict(checks)
    if as_json:
        echo_json(
            {
                "profile": facts.profile,
                "result": {0: "ok", 1: "failed", 3: "degraded"}[code],
                "checks": [asdict(c) for c in checks],
            }
        )
    else:
        theme = _ansi.detect_theme()
        width = max(len(c.title) for c in checks)
        for check in checks:
            dot = _ansi.dot(theme, _DOTS[check.state])
            click.echo(f"{dot} {check.title.ljust(width)}  {plain(check.detail)}")
            if check.fix:
                click.echo(f"  {' ' * width}  {theme.accent(check.fix)}")
        broken = sum(1 for c in checks if c.fix)
        click.echo("")
        if broken:
            click.echo(f"{broken} to fix. Start with the first one, then run this again.")
        else:
            click.echo("Nothing to fix.")
    if code:
        raise click.exceptions.Exit(code=code)


__all__ = ["doctor"]
