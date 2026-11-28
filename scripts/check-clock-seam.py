#!/usr/bin/env python3
"""Guard the clock seam: code on ADOS time stays on it.

Code on the seam runs its control loops, timers and freshness checks on ADOS
time (``ados_time`` / ``ados_protocol::simclock`` / ``ados_sdk::clock`` in
Rust, ``ados.sdk.clock`` in Python), so a simulator running at N× drives it at
N×. A wall-clock read or timer there would run at 1× underneath it. This guard
fails on any of these in a file on the seam:

* Rust: ``Instant::now()``, ``SystemTime::now``, ``tokio::time::interval(``,
  ``tokio::time::sleep(``, ``tokio::time::timeout(``, ``thread::sleep``,
  ``mono_ns()`` (the host's ``CLOCK_MONOTONIC``, ``framebus::mono_ns``)
* Python: ``time.monotonic(``, ``asyncio.sleep(`` (``asyncio.sleep(0)``, a
  yield, is fine)

unless an ``allow`` line names the file and the pattern with the reason it
must stay on real time (reconnect backoff, link liveness, latency
measurement, hardware waits).

The seam is every file a ``seam`` line names, plus every source file under a
``scope`` directory that no ``except`` line covers. Test code is not on the
seam: a file named ``tests.rs`` or ``*_tests.rs``, a file under a ``tests``
directory, and a Rust file's trailing inline ``#[cfg(test)] mod … {`` block.

File format, one entry per line, ``#`` comments::

    seam   <path>
    scope  <dir>
    except <path or dir>
    allow  <path> <pattern> -- <reason>

Usage::

    python3 scripts/check-clock-seam.py [--root DIR] [--list FILE]
    python3 scripts/check-clock-seam.py --self-test
"""

from __future__ import annotations

import argparse
import re
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

RUST = [
    "Instant::now()",
    "SystemTime::now",
    "tokio::time::interval(",
    "tokio::time::sleep(",
    "tokio::time::timeout(",
    "thread::sleep",
    "mono_ns()",
]
PYTHON = ["time.monotonic(", "asyncio.sleep("]
YIELD = re.compile(r"asyncio\.sleep\(\s*0\s*\)")
SOURCE_SUFFIXES = {".rs", ".py"}


@dataclass
class SeamList:
    seams: list[str] = field(default_factory=list)
    scopes: list[str] = field(default_factory=list)
    excepts: list[str] = field(default_factory=list)
    allow: set[tuple[str, str]] = field(default_factory=set)


def parse(text: str) -> SeamList:
    out = SeamList()
    for n, raw in enumerate(text.splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        kind, _, rest = line.partition(" ")
        rest = rest.strip()
        if kind == "seam" and rest:
            out.seams.append(rest)
        elif kind == "scope" and rest:
            out.scopes.append(rest.rstrip("/"))
        elif kind == "except" and rest:
            out.excepts.append(rest.rstrip("/"))
        elif kind == "allow" and " -- " in rest:
            head, _, reason = rest.partition(" -- ")
            path, _, pattern = head.strip().partition(" ")
            if not (path and pattern.strip() and reason.strip()):
                raise SystemExit(f"clock-seam list line {n}: allow needs path, pattern and reason")
            out.allow.add((path, pattern.strip()))
        else:
            raise SystemExit(
                f"clock-seam list line {n}: expected 'seam <path>', 'scope <dir>', "
                "'except <path>' or 'allow <path> <pattern> -- <reason>'"
            )
    return out


def is_test_file(rel: str) -> bool:
    parts = rel.split("/")
    name = parts[-1]
    return "tests" in parts[:-1] or name in ("tests.rs", "tests.py") or name.endswith(("_tests.rs", "_tests.py"))


def covered(rel: str, prefixes: list[str]) -> bool:
    return any(rel == p or rel.startswith(p + "/") for p in prefixes)


def seam_files(root: Path, lst: SeamList) -> tuple[list[str], list[str]]:
    """The files on the seam, and the scope directories that are missing."""
    files: list[str] = list(lst.seams)
    missing: list[str] = []
    for scope in lst.scopes:
        d = root / scope
        if not d.is_dir():
            missing.append(scope)
            continue
        for p in sorted(d.rglob("*")):
            if p.suffix not in SOURCE_SUFFIXES or not p.is_file():
                continue
            rel = p.relative_to(root).as_posix()
            if is_test_file(rel) or covered(rel, lst.excepts) or rel in files:
                continue
            files.append(rel)
    return files, missing


INLINE_TEST = re.compile(r"^\s*#\[cfg\(test\)\]\s*$")
INLINE_MOD = re.compile(r"^\s*(pub(\([^)]*\))?\s+)?mod\s+\w+\s*\{")


def production_lines(lines: list[str]) -> list[str]:
    """A Rust file's lines before its inline ``#[cfg(test)] mod … {`` block."""
    for i, line in enumerate(lines):
        if INLINE_TEST.match(line):
            nxt = next((ln for ln in lines[i + 1 :] if ln.strip()), "")
            if INLINE_MOD.match(nxt):
                return lines[:i]
    return lines


def violations(root: Path, lst: SeamList) -> list[str]:
    files, missing = seam_files(root, lst)
    out = [f"{d}: listed as a scope but missing" for d in missing]
    for rel in files:
        path = root / rel
        if not path.is_file():
            out.append(f"{rel}: listed as a seam but missing")
            continue
        rust = path.suffix == ".rs"
        patterns = RUST if rust else PYTHON
        lines = path.read_text(encoding="utf-8").splitlines()
        if rust:
            lines = production_lines(lines)
        for n, line in enumerate(lines, 1):
            code = line.split("//", 1)[0] if rust else line.split("#", 1)[0]
            for p in patterns:
                if p not in code or (rel, p) in lst.allow:
                    continue
                if p == "asyncio.sleep(" and YIELD.search(code) and code.count(p) == 1:
                    continue
                out.append(f"{rel}:{n}: {p} in a file on ADOS time")
    return out


def self_test() -> int:
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        (root / "a.rs").write_text("fn f() { let t = Instant::now(); }\n// Instant::now() in a comment\n")
        (root / "b.py").write_text("await asyncio.sleep(0.1)\nawait asyncio.sleep(0)\n")
        (root / "c.rs").write_text("let mut i = tokio::time::interval(p);\n")
        crate = root / "crate" / "src"
        (crate / "core").mkdir(parents=True)
        (crate / "tests").mkdir()
        (crate / "edge").mkdir()
        (crate / "core" / "loop.rs").write_text(
            "fn f() { std::thread::sleep(d); }\n"
            "let t = ados_protocol::framebus::mono_ns();\n"
            "#[cfg(test)]\nmod t;\n"
            "let s = SystemTime::now();\n"
            "#[cfg(test)]\n\nmod tests {\n    let t = Instant::now();\n}\n"
        )
        (crate / "core" / "loop_tests.rs").write_text("let t = Instant::now();\n")
        (crate / "tests" / "x.rs").write_text("let t = Instant::now();\n")
        (crate / "edge" / "link.rs").write_text("tokio::time::timeout(d, f).await;\n")
        (crate / "kept.rs").write_text("tokio::time::timeout(d, f).await;\n")
        lst = parse(
            "seam a.rs\nseam b.py\nseam c.rs\nallow c.rs tokio::time::interval( -- test\n"
            "scope crate/src\nexcept crate/src/edge\n"
            "allow crate/src/kept.rs tokio::time::timeout( -- test\n"
        )
        got = violations(root, lst)
        want = [
            "a.rs:1: Instant::now() in a file on ADOS time",
            "b.py:1: asyncio.sleep( in a file on ADOS time",
            "crate/src/core/loop.rs:1: thread::sleep in a file on ADOS time",
            "crate/src/core/loop.rs:2: mono_ns() in a file on ADOS time",
            "crate/src/core/loop.rs:5: SystemTime::now in a file on ADOS time",
        ]
        if got != want:
            print(f"self-test FAILED: {got!r} != {want!r}")
            return 1
    print("self-test ok")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default=Path(__file__).resolve().parent.parent, type=Path)
    ap.add_argument("--list", type=Path)
    ap.add_argument("--self-test", action="store_true")
    a = ap.parse_args()
    if a.self_test:
        return self_test()
    path = a.list or a.root / "scripts" / "clock-seam-allow.txt"
    lst = parse(path.read_text(encoding="utf-8"))
    bad = violations(a.root, lst)
    for b in bad:
        print(b)
    if bad:
        print(f"{len(bad)} wall-clock use(s) in files on ADOS time; move them onto the clock or allow them with a reason in {path}")
        return 1
    files, _ = seam_files(a.root, lst)
    print(f"clock seam ok: {len(files)} file(s) on ADOS time")
    return 0


if __name__ == "__main__":
    sys.exit(main())
