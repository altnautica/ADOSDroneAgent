#!/usr/bin/env python3
"""Generate ``docs/api-surface.md``: every HTTP route the agent serves.

There is no single place today that states which agent route each client
depends on, so a route rename lands as a silent 404 in one of five clients.
This writes that place from the producer rather than from a hand-kept list:
the route table ``ados-control`` builds its router from
(``crates/ados-control/src/routes/register/`` plus each
``crates/ados-control-*/src`` domain's ``register``), dumped as JSON
by ``cargo run -p ados-control --example api-surface``.

Run it after adding, removing or renaming a route:

    ADOSDroneAgent/.venv/bin/python scripts/gen-api-surface.py

``--check`` renders the table without writing it and exits 1 when the
committed file differs, so CI catches a route change nobody regenerated.

Two guards keep the committed file honest without anyone remembering to run
this: ``crates/ados-control/tests/api_surface.rs`` fails when the table
drifts from ``native_route_table()``, and ``scripts/check-api-surface.py``
fails when a client calls a path the table does not carry.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
OUT = REPO / "docs" / "api-surface.md"

# The logging store's own query edge. A separate listener on its own port, not
# part of either HTTP front, but a real surface two clients dial -- Mission
# Control's `direct` log tier and `ados logs`.
LOGD_PORT = 8090
LOGD_PATHS = [
    "/v1/query",
    "/v1/tail",
    "/v1/aggregate",
    "/v1/export",
    "/v1/sessions",
    "/v1/stats",
    "/v1/healthz",
    "/v1/openapi.json",
]

# Paths the front's fallback answers without a native route: the HLS playback
# plane (relayed to mediamtx on loopback) and the operator UI bundles.
FRONT_FALLBACK = [
    ("GET", "/hls/{*path}", "relayed to mediamtx on loopback"),
    ("GET", "/cockpit/{*path}", "on-box cockpit bundle"),
    ("GET", "/", "dashboard bundle; its client routes and assets beneath it"),
]

# Paths served with no credential at all, by design. Recorded beside the route
# so a reader does not have to cross-reference `auth::is_public` to learn that
# a mutating route answers an unauthenticated caller.
UNAUTHENTICATED = {
    ("GET", "/healthz"),
    ("GET", "/api/ping"),
    ("GET", "/api/pairing/info"),
    ("POST", "/api/pairing/claim"),
    ("GET", "/api/version"),
    ("GET", "/api/dashboard/pin/status"),
    ("POST", "/api/dashboard/pin/verify"),
    ("POST", "/api/dashboard/pin/set"),
    ("WS", "/api/v1/ground-station/ws/uplink"),
    ("WS", "/api/v1/ground-station/pic/events"),
    ("WS", "/api/v1/ground-station/ws/mesh"),
    ("WS", "/api/v1/ground-station/ws/buttons"),
    ("WS", "/api/v1/nav/stream"),
    ("WS", "/api/v1/pilot/stream"),
    ("WS", "/api/v1/fc-setup/stream"),
    ("WS", "/api/v1/setup/cloudflare/logs"),
}


def native_routes() -> list[tuple[str, str]]:
    """``(method, path)`` for every route the native front serves itself."""
    proc = subprocess.run(
        ["cargo", "run", "--quiet", "-p", "ados-control", "--example", "api-surface"],
        cwd=REPO / "crates",
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        raise SystemExit("dumping the native route table failed")
    rows = json.loads(proc.stdout)
    return [(r["method"], r["path"]) for r in rows]


def table(rows: list[tuple[str, str, str]]) -> list[str]:
    lines = ["| Method | Path | Notes |", "| --- | --- | --- |"]
    for method, path, note in rows:
        lines.append(f"| {method} | `{path}` | {note} |")
    return lines


def note_for(method: str, path: str) -> str:
    """The posture facts a reader would otherwise have to cross-reference.

    Both can be true of one route and both matter: `POST /api/dashboard/pin/set`
    answers an unauthenticated caller by design (trust-on-first-use) AND is
    refused over the radio relay.
    """
    notes = []
    if (method, path) in UNAUTHENTICATED:
        notes.append("unauthenticated by design")
    if any(relay_covers(denied, path) for denied in RELAY_FORBIDDEN):
        notes.append("relay-forbidden")
    return "; ".join(notes)


def relay_covers(denied: str, path: str) -> bool:
    """Mirrors `auth::gates::path_covers`: `denied` covers the same route and
    anything beneath it, and a `{name}` segment in `denied` matches any one
    non-empty segment."""
    actual = path.split("/")
    wanted = denied.split("/")
    if len(actual) < len(wanted):
        return False
    for want, seg in zip(wanted, actual):
        if len(want) >= 2 and want.startswith("{") and want.endswith("}"):
            if not seg:
                return False
        elif seg != want:
            return False
    return True


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    unknown = [a for a in args if a != "--check"]
    if unknown:
        sys.stderr.write(f"unknown arguments: {' '.join(unknown)}\n")
        return 2
    check = "--check" in args
    native = sorted(set(native_routes()), key=lambda r: (r[1], r[0]))

    body: list[str] = [
        "# Agent HTTP surface",
        "",
        "Every route the agent serves, and who serves it. Generated -- do not",
        "hand-edit. Regenerate with:",
        "",
        "```",
        "ADOSDroneAgent/.venv/bin/python scripts/gen-api-surface.py",
        "```",
        "",
        "Two guards keep it true. `crates/ados-control/tests/api_surface.rs`",
        "fails when the native section drifts from the route table the",
        "router is built from. `scripts/check-api-surface.py` fails when any",
        "client calls a path this table does not carry, which is what turns a",
        "one-sided route rename from a silent 404 into a build failure.",
        "",
        "A `{name}` segment matches one path segment; `{*name}` swallows the",
        "tail. Method `WS` marks a route that answers only a WebSocket upgrade;",
        "a plain HTTP request to it is not served.",
        "",
        "## Native — `ados-control` on :8080",
        "",
        "The front answers these itself. They take its own auth lane: rate",
        "limiter, pairing gate, MCP-scope admission. The `/api/v1/setup` routes",
        "take the setup lane instead: the setup token or the key, never an MCP",
        "token.",
        "",
    ]
    body += table([(m, p, note_for(m, p)) for m, p in native])
    body += [
        "",
        f"{len(native)} native routes.",
        "",
        "## Front fallback — `ados-control` on :8080, outside the route table",
        "",
        "Answered by the front's fallback after the posture check. Any other",
        "path under `/api` is a `404`.",
        "",
    ]
    body += table(FRONT_FALLBACK)
    body += [
        "",
        f"## Logging store — `ados-logd` on :{LOGD_PORT}",
        "",
        "A separate listener on its own port, dialled directly by Mission",
        "Control's `direct` log tier and by `ados logs`. Not reachable through",
        "the front.",
        "",
    ]
    body += table([("GET", p, "") for p in LOGD_PATHS])
    body += [
        "",
        "## Not an HTTP route",
        "",
        "| Surface | Where |",
        "| --- | --- |",
        "| MAVLink WebSocket | `ws://<host>:8765/` — `ados-mavlink-router`, "
        "ticket or `X-ADOS-Key` |",
        "| Relayed drone surface | "
        "`/api/v1/ground-station/relay-proxy/{peer_device_id}/{*path}` — the "
        "`{*path}` is the drone's own path from this table |",
        "",
    ]
    rendered = "\n".join(body) + "\n"
    if check:
        current = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if current != rendered:
            sys.stderr.write(
                f"{OUT.relative_to(REPO)} is stale; regenerate with: "
                "ADOSDroneAgent/.venv/bin/python scripts/gen-api-surface.py\n"
            )
            return 1
        print(f"{OUT.relative_to(REPO)} is current: {len(native)} native")
        return 0
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("w", encoding="utf-8", newline="\n") as fh:
        fh.write(rendered)
    print(f"wrote {OUT.relative_to(REPO)}: {len(native)} native")
    return 0


# Mirrors `auth::RELAY_FORBIDDEN_PATHS`. The Rust test
# `every_denylisted_path_is_a_route_something_actually_serves` reads this file
# back and asserts each of those literals appears above, so a denylist entry
# that matches no served path fails the build instead of reading as protection.
RELAY_FORBIDDEN = {
    "/api/pairing/claim",
    "/api/pairing/unpair",
    "/api/mcp/tokens",
    "/api/mcp/revoke",
    "/api/dashboard/pin/set",
    "/api/dashboard/pin/clear",
    "/api/v1/security/api-key",
    "/api/plugins/capability-token",
    "/api/wfb/pair/local-bind",
    "/api/wfb/pair/unpair",
    "/api/v1/ground-station/wfb/pair",
    "/api/mavlink/signing/disable-on-fc",
    "/api/v1/setup/reset",
    "/api/v1/setup/apply",
    "/api/v1/setup/profile",
    "/api/v1/setup/remote-access/cloudflare",
    "/api/v1/ground-station/factory-reset",
    "/api/v1/setup/shutdown",
}


if __name__ == "__main__":
    raise SystemExit(main())
