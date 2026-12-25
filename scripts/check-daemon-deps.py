#!/usr/bin/env python3
"""Keep the agent's daemons apart: no crate depends on a daemon's crate.

A daemon is a process of its own. A crate that links another daemon's crate for
a constant or a sidecar reader couples the two builds and hides the seam between
the processes. What daemons share belongs in a library crate: ``ados-link-model``
(link facts), ``ados-service`` (entry-point plumbing), ``ados-config`` or
``ados-protocol``.

A daemon crate is a workspace member that builds a program some unit in
``data/systemd/`` starts, unless the crate is published: a published crate's
library is a public API, whatever program ships beside it.

Every normal, build and target dependency counts, optional ones included, from
any workspace member, so a library between two daemons does not hide the edge.
Development dependencies do not: they never reach a shipped binary.

An edge that has to stay is listed with its reason in
``scripts/daemon-deps-allow.txt``. A listed edge that is gone fails the check,
so the list only shrinks.

Usage::

    python3 scripts/check-daemon-deps.py              # check, exit 1 on a violation
    python3 scripts/check-daemon-deps.py --self-test  # prove the check bites
"""

from __future__ import annotations

import argparse
import re
import sys
import tempfile
import tomllib
from collections.abc import Iterator
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ALLOW = Path("scripts/daemon-deps-allow.txt")
UNITS = Path("data/systemd")
EXEC = re.compile(r"^Exec(?:Start|StartPre|StartPost)=[-@:+!]*/opt/ados/bin/(\S+)", re.MULTILINE)
Edge = tuple[str, str]


def members(root: Path) -> dict[str, dict]:
    """Every workspace member's manifest, by package name."""
    crates = root / "crates"
    workspace = tomllib.loads((crates / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    out = {}
    for member in workspace["members"]:
        manifest = tomllib.loads((crates / member / "Cargo.toml").read_text(encoding="utf-8"))
        manifest["_has_main"] = (crates / member / "src" / "main.rs").is_file()
        out[manifest["package"]["name"]] = manifest
    return out


def programs(manifest: dict) -> set[str]:
    """The programs a crate builds."""
    named = {b["name"] for b in manifest.get("bin", [])}
    paths = {b.get("path", "src/main.rs") for b in manifest.get("bin", [])}
    if manifest["_has_main"] and "src/main.rs" not in paths:
        named.add(manifest["package"]["name"])
    return named


def daemons(root: Path, manifests: dict[str, dict]) -> set[str]:
    started: set[str] = set()
    for unit in sorted((root / UNITS).glob("*.service")):
        started.update(EXEC.findall(unit.read_text(encoding="utf-8")))
    return {
        name
        for name, manifest in manifests.items()
        if manifest["package"].get("publish") is False and programs(manifest) & started
    }


def dependencies(manifest: dict) -> Iterator[str]:
    """The package names a crate links, development dependencies aside."""
    for table in (manifest, *manifest.get("target", {}).values()):
        for kind in ("dependencies", "build-dependencies"):
            for key, spec in table.get(kind, {}).items():
                yield spec.get("package", key) if isinstance(spec, dict) else key


def edges(manifests: dict[str, dict], daemon_crates: set[str]) -> set[Edge]:
    return {
        (name, dep)
        for name, manifest in manifests.items()
        for dep in dependencies(manifest)
        if dep in daemon_crates and dep != name
    }


def read_allow(path: Path) -> tuple[dict[Edge, str], list[str]]:
    """The listed edges with their reasons, and the lines that are not one."""
    allowed: dict[Edge, str] = {}
    errors = []
    for number, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        found = re.fullmatch(r"(\S+) -> (\S+): (.+)", line)
        if found is None:
            errors.append(f"{path.name}:{number}: expected '<crate> -> <crate>: <reason>': {line}")
        else:
            allowed[(found[1], found[2])] = found[3]
    return allowed, errors


def check(root: Path) -> list[str]:
    manifests = members(root)
    daemon_crates = daemons(root, manifests)
    if not daemon_crates:
        return [f"no daemon crate found from {UNITS}: this check stopped measuring anything"]
    allowed, errors = read_allow(root / ALLOW)
    found = edges(manifests, daemon_crates)
    errors += [
        f"{a} depends on the daemon crate {b}: move what they share to a library crate"
        for a, b in sorted(found - allowed.keys())
    ]
    errors += [
        f"stale entry in {ALLOW} (the dependency is gone; delete it): {a} -> {b}"
        for a, b in sorted(allowed.keys() - found)
    ]
    return errors


def plant(root: Path, allow: str, **extra: str) -> None:
    """A workspace of two daemons, a published program and a shared library;
    ``extra`` is appended to a crate's manifest."""
    crates = {
        "ados-one": 'publish = false\n[[bin]]\nname = "ados-first"\npath = "src/bin/first.rs"\n',
        "ados-two": "publish = false\n",
        "ados-lib": "publish = false\n",
        "ados-pub": "",
    }
    (root / "scripts").mkdir()
    (root / ALLOW).write_text(allow, encoding="utf-8")
    (root / UNITS).mkdir(parents=True)
    for program in ("ados-first --role x", "ados-two", "ados-pub"):
        unit = root / UNITS / f"{program.split()[0]}.service"
        unit.write_text(f"[Service]\nExecStart=/opt/ados/bin/{program}\n", encoding="utf-8")
    for name, body in crates.items():
        (root / "crates" / name / "src").mkdir(parents=True)
        if name in ("ados-two", "ados-pub"):
            (root / "crates" / name / "src" / "main.rs").touch()
        manifest = f'[package]\nname = "{name}"\n{body}{extra.get(name.replace("-", "_"), "")}'
        (root / "crates" / name / "Cargo.toml").write_text(manifest, encoding="utf-8")
    listed = ", ".join(f'"{name}"' for name in crates)
    (root / "crates" / "Cargo.toml").write_text(
        f"[workspace]\nmembers = [{listed}]\n", encoding="utf-8"
    )


def self_test() -> int:
    linux = "[target.'cfg(target_os = \"linux\")'.dependencies]\n"
    listed = "ados-one -> ados-two: a reason\n"
    to_two = '[dependencies]\nados-two = { path = "../ados-two" }\n'
    cases: list[tuple[str, int, str, dict[str, str]]] = [
        ("a clean tree", 0, "", {}),
        ("a daemon on a daemon", 1, "", {"ados_one": to_two}),
        ("a listed edge", 0, listed, {"ados_one": to_two}),
        ("a listed edge without a reason", 2, "ados-one -> ados-two\n", {"ados_one": to_two}),
        ("a listed edge that is gone", 1, listed, {}),
        ("a library on a daemon", 1, "", {"ados_lib": to_two}),
        (
            "a renamed, optional, Linux-only edge",
            1,
            "",
            {
                "ados_two": linux
                + 'x = { path = "../ados-one", package = "ados-one", optional = true }\n'
            },
        ),
        ("a development dependency", 0, "", {"ados_one": to_two.replace("[", "[dev-", 1)}),
        ("a published program's library", 0, "", {"ados_one": to_two.replace("two", "pub")}),
    ]
    failed = 0
    for what, expected, allow, extra in cases:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            plant(root, allow, **extra)
            errors = check(root)
        if len(errors) != expected:
            print(f"SELF-TEST FAILED: {what}: {len(errors)} errors, expected {expected}: {errors}")
            failed = 1
    if not failed:
        print(f"self-test: {len(cases)} planted workspaces judged as expected")
    return failed


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--self-test", action="store_true", help="prove the check bites")
    if parser.parse_args().self_test:
        return self_test()
    errors = check(REPO)
    for error in errors:
        print(error)
    if errors:
        return 1
    print("check-daemon-deps: no crate depends on a daemon crate beyond the listed edges")
    return 0


if __name__ == "__main__":
    sys.exit(main())
