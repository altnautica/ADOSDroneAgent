#!/usr/bin/env python3
"""Keep the CI path lists in step with the files the Rust binaries embed.

A file outside ``crates/`` that a crate compiles in (``include_str!``,
``include_bytes!``, ``include!``, a build script, a path dependency) changes
the shipped binaries exactly as a source edit does. Two lists must know it:

* the ``paths`` filters of ``.github/workflows/rust.yml``, which decide whether
  a change is tested and published, and from which release.yml takes the paths
  a tag must share with its published binaries;
* ``is_shipped_path`` in ``scripts/check-version-bumped.sh``, which decides
  whether a change needs a version bump. Files only test code embeds are left
  out of this one.

The push filter must also equal the pull-request filter, workflows aside.

Usage::

    python3 scripts/check-rust-paths.py              # check both lists
    python3 scripts/check-rust-paths.py --self-test
    python3 scripts/check-rust-paths.py --pathspecs  # the filter, for git
    python3 scripts/check-rust-paths.py --simulation-needed <base>

``--simulation-needed`` prints ``yes`` when the tree at HEAD differs from
<base> in anything the simulation suites (``ados-pilot --test dst``,
``ados-planning --test forest``) are built from: their crates, the workspace
crates those depend on, and the files these embed. It also prints ``yes`` when
<base> is not a commit in this clone, so a missing base never skips the suites.
Versions in ``Cargo.lock`` are left out, because every release bump rewrites
that file; the weekly and release-tag runs cover them.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path

WORKFLOWS = ".github/workflows/"
RUST_WORKFLOW = WORKFLOWS + "rust.yml"
SIMULATION_WORKFLOW = WORKFLOWS + "simulation.yml"
VERSION_CHECK = "scripts/check-version-bumped.sh"
SIMULATION_CRATES = ("ados-pilot", "ados-planning")

INCLUDE = re.compile(r"\binclude(?:_str|_bytes)?!\s*[(\[{]\s*")
LITERAL = re.compile(r'"([^"\\]+)"')
MANIFEST_CONCAT = re.compile(
    r'concat!\s*\(\s*env!\s*\(\s*"CARGO_MANIFEST_DIR"\s*\)\s*,\s*"([^"\\]+)"'
)
TEST_FILE = re.compile(r"(^|/)(tests|benches|examples)(/|\.rs$)|_tests\.rs$")
TEST_MODULE = re.compile(r"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{")


@dataclass(frozen=True)
class Embed:
    """One file outside ``crates/`` that a crate compiles in."""

    path: str
    source: str
    shipped: bool


def rust_sources(crates: Path) -> list[Path]:
    """Every Rust file of the workspace, build output aside."""
    found = []
    for base, dirs, files in os.walk(crates):
        dirs[:] = [d for d in dirs if d != "target"]
        found += [Path(base, f) for f in files if f.endswith(".rs")]
    return sorted(found)


def crate_dir(file: Path) -> Path:
    return next(p for p in file.parents if (p / "Cargo.toml").is_file())


def in_repo(root: Path, base: Path, relative: str) -> str:
    return Path(os.path.normpath(base / relative)).relative_to(root).as_posix()


def is_test_code(source: str, text: str, at: int) -> bool:
    """Whether the code at offset ``at`` compiles only for tests."""
    if TEST_FILE.search(source):
        return True
    module = TEST_MODULE.search(text)
    if module and at > module.start():
        return True
    item = re.split(r"[;}]", text[:at])[-1]
    return "#[cfg(test)]" in item


def embeds(root: Path) -> tuple[list[Embed], list[str]]:
    """The files outside ``crates/`` compiled in, and the includes this
    script cannot resolve to a file."""
    found: list[Embed] = []
    unresolved: list[str] = []

    def add(path: str, source: str, shipped: bool) -> None:
        if not path.startswith("crates/"):
            found.append(Embed(path, source, shipped))

    for file in rust_sources(root / "crates"):
        source = file.relative_to(root).as_posix()
        text = re.sub(r"^\s*//.*$", "", file.read_text(encoding="utf-8"), flags=re.M)
        for match in INCLUDE.finditer(text):
            shipped = not is_test_code(source, text, match.start())
            if literal := LITERAL.match(text, match.end()):
                add(in_repo(root, file.parent, literal[1]), source, shipped)
            elif concat := MANIFEST_CONCAT.match(text, match.end()):
                add(in_repo(root, crate_dir(file), concat[1].lstrip("/")), source, shipped)
            elif "OUT_DIR" not in text[match.end() : match.end() + 60]:
                unresolved.append(source)

    for manifest in sorted((root / "crates").glob("*/Cargo.toml")):
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
        source = manifest.relative_to(root).as_posix()
        for _, spec in dependencies(data):
            if isinstance(spec, dict) and "path" in spec:
                add(in_repo(root, manifest.parent, spec["path"]) + "/Cargo.toml", source, True)
        script = manifest.parent / (data.get("package", {}).get("build") or "build.rs")
        if script.is_file():
            source = script.relative_to(root).as_posix()
            for literal in LITERAL.finditer(script.read_text(encoding="utf-8")):
                if literal[1].startswith("../"):
                    path = in_repo(root, manifest.parent, literal[1])
                    add(path + "/any" if (root / path).is_dir() else path, source, True)
    return found, unresolved


def dependencies(manifest: dict) -> list[tuple[str, object]]:
    """Every dependency of a crate manifest, target tables included."""
    kinds = ("dependencies", "dev-dependencies", "build-dependencies")
    tables = [manifest, *manifest.get("target", {}).values()]
    return [item for t in tables for k in kinds for item in t.get(k, {}).items()]


def path_filter(workflow: str, event: str) -> list[str]:
    """The ``paths`` list of one trigger of a workflow."""
    trigger = re.search(rf"^  {event}:\n((?:    .*\n|\s*\n)+)", workflow, re.M)
    block = trigger and re.search(r"^    paths:\n((?:      .*\n|\s*\n)+)", trigger[1], re.M)
    paths = re.findall(r"^      - [\"']?([^\"'\s]+)", block[1], re.M) if block else []
    if not paths:
        raise SystemExit(f"ERROR: no {event} paths filter found in {RUST_WORKFLOW}")
    return paths


def filter_regex(pattern: str) -> re.Pattern[str]:
    """A workflow path filter: ``**`` crosses directories, ``*`` does not."""
    parts = re.split(r"(\*\*/|\*\*|\*)", pattern)
    wild = {"**/": "(?:.*/)?", "**": ".*", "*": "[^/]*"}
    return re.compile("".join(wild.get(p, re.escape(p)) for p in parts))


def check(root: Path) -> list[str]:
    """Every way the path lists miss an embedded file."""
    workflow = (root / RUST_WORKFLOW).read_text(encoding="utf-8")
    filters = {event: path_filter(workflow, event) for event in ("push", "pull_request")}
    found, unresolved = embeds(root)
    problems = [f"{s}: include argument is not a path this check can read" for s in unresolved]

    sources = {event: {p for p in paths if not p.startswith(WORKFLOWS)} for event, paths in filters.items()}
    for path in sorted(sources["push"] ^ sources["pull_request"]):
        problems.append(f"{RUST_WORKFLOW}: {path} is in only one of the push and pull_request filters")

    for event, paths in filters.items():
        patterns = [filter_regex(p) for p in paths]
        for embed in found:
            if not any(p.fullmatch(embed.path) for p in patterns):
                problems.append(f"{RUST_WORKFLOW}: the {event} filter misses {embed.path} (embedded by {embed.source})")

    shipped = {e.path: e.source for e in found if e.shipped}
    if shipped:
        result = subprocess.run(
            ["bash", VERSION_CHECK, "--not-shipped", *sorted(shipped)],
            cwd=root, capture_output=True, text=True, check=True,
        )
        for path in result.stdout.split():
            problems.append(f"{VERSION_CHECK}: is_shipped_path misses {path} (embedded by {shipped[path]})")
    return sorted(set(problems))


def simulation_paths(root: Path) -> list[str]:
    """Git pathspecs of everything the simulation suites are built from."""
    workspace = tomllib.loads((root / "crates/Cargo.toml").read_text(encoding="utf-8"))
    shared = workspace.get("workspace", {}).get("dependencies", {})
    crates: set[str] = set()
    todo = list(SIMULATION_CRATES)
    while todo:
        name = todo.pop()
        if name in crates:
            continue
        crates.add(name)
        manifest = tomllib.loads((root / "crates" / name / "Cargo.toml").read_text(encoding="utf-8"))
        for dep, spec in dependencies(manifest):
            base = name
            if isinstance(spec, dict) and spec.get("workspace"):
                base, spec = ".", shared[dep]
            if isinstance(spec, dict) and "path" in spec:
                todo.append(os.path.normpath(os.path.join(base, spec["path"])))
    embedded = {e.path for e in embeds(root)[0] if e.source.split("/")[1] in crates}
    return [f"crates/{c}" for c in sorted(crates)] + sorted(embedded) + [SIMULATION_WORKFLOW]


def simulation_needed(root: Path, base: str) -> bool:
    """Whether HEAD differs from ``base`` in anything the suites build from."""
    known = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", f"{base}^{{commit}}"],
        cwd=root, capture_output=True,
    )
    if known.returncode != 0:
        print(f"{base or '(no base)'} is not a commit here; the suites run", file=sys.stderr)
        return True
    paths = simulation_paths(root)
    diff = subprocess.run(
        ["git", "diff", "--name-only", base, "HEAD", "--", *paths],
        cwd=root, capture_output=True, text=True, check=True,
    )
    print(f"changed since {base}:\n{diff.stdout or '(nothing the suites are built from)'}", file=sys.stderr)
    return bool(diff.stdout.strip())


SAMPLE_WORKFLOW = """on:
  push:
    branches: [main]
    paths:
      - "crates/**"
      # A comment inside the list.
      - "shared/spec/*.json"
      - ".github/workflows/**"
  pull_request:
    paths:
      - "crates/**"
      - "shared/spec/*.json"
      - ".github/workflows/rust.yml"
jobs: {}
"""


def self_test(root: Path) -> list[str]:
    """Plant each kind of uncovered file in a small tree and require a hit."""
    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        tree = Path(os.path.realpath(tmp))
        lib = tree / "crates/demo/src/lib.rs"
        build = tree / "crates/demo/build.rs"
        workflow = tree / RUST_WORKFLOW
        for file in (lib, workflow, tree / VERSION_CHECK):
            file.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(root / VERSION_CHECK, tree / VERSION_CHECK)
        (tree / "crates/demo/Cargo.toml").write_text('[package]\nname = "demo"\n')

        def expect(what: str, rust: str, want: list[str], *, script: str = "", yml: str = SAMPLE_WORKFLOW) -> None:
            lib.write_text(rust)
            build.write_text(script)
            workflow.write_text(yml)
            got = check(tree)
            if len(got) != len(want) or not all(any(w in g for g in got) for w in want):
                failures.append(f"{what}: expected {want}, got {got}")

        push, pull = "push filter misses", "pull_request filter misses"
        bump = "is_shipped_path misses"
        up = "../../.."
        expect("no embed", "fn f() {}\n", [])
        expect("an embed in the crate", 'const A: &str = include_str!("../a.txt");\n', [])
        expect("a covered test embed", f'#[cfg(test)]\nmod tests {{\n const A: &str = include_str!("{up}/shared/spec/a.json");\n}}\n', [])
        expect("an embed the filters cover and the bump check misses",
               f'const A: &str = include_str!("{up}/shared/spec/a.json");\n', [bump])
        expect("an embed nothing covers", f'const A: &[u8] = include_bytes!(\n    "{up}/other/a.bin"\n);\n', [push, pull, bump])
        expect("a deeper path than the filter", f'const A: &str = include_str!("{up}/shared/spec/sub/a.json");\n', [push, pull, bump])
        expect("a manifest-relative embed", 'const A: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../other/a"));\n', [push, pull, bump])
        expect("a build script input", "", [push, pull, bump], script='fn main() { read("../../other/a.proto"); }\n')
        expect("an unreadable argument", "const A: &str = include_str!($path);\n", ["not a path this check can read"])
        expect("filters that differ", "", ["only one of the push and pull_request filters"],
               yml=SAMPLE_WORKFLOW.replace('      - "shared/spec/*.json"\n', "", 1))
    return failures + simulation_self_test()


def simulation_self_test() -> list[str]:
    """Change one file at a time and require the scope to notice exactly the
    ones the suites are built from."""
    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        tree = Path(os.path.realpath(tmp))

        def git(*args: str) -> str:
            identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]
            return subprocess.run(["git", *identity, *args], cwd=tree, capture_output=True, text=True, check=True).stdout.strip()

        def write(path: str, text: str) -> None:
            (tree / path).parent.mkdir(parents=True, exist_ok=True)
            (tree / path).write_text(text)

        write("crates/Cargo.toml", '[workspace.dependencies]\nwire = { path = "wire" }\n')
        write("crates/ados-pilot/Cargo.toml", '[dependencies]\nwire = { workspace = true }\n[dev-dependencies]\nados-pilot = { path = "." }\n')
        write("crates/ados-planning/Cargo.toml", '[dependencies]\nmaths = { path = "../maths" }\n')
        for crate in ("wire", "maths", "other"):
            write(f"crates/{crate}/Cargo.toml", "")
            write(f"crates/{crate}/src/lib.rs", "")
        write("crates/ados-pilot/src/lib.rs", 'const S: &str = include_str!("../../../spec/s.json");\n')
        write("spec/s.json", "{}")
        git("init", "-q")
        git("add", "-A")
        git("commit", "-qm", "base")
        base = git("rev-parse", "HEAD")

        cases = {
            "crates/ados-pilot/src/lib.rs": True,
            "crates/wire/src/lib.rs": True,
            "crates/maths/src/lib.rs": True,
            "spec/s.json": True,
            SIMULATION_WORKFLOW: True,
            "crates/other/src/lib.rs": False,
            "docs/a.md": False,
        }
        for path, needed in cases.items():
            git("reset", "-q", "--hard", base)
            before = (tree / path).read_text() if (tree / path).is_file() else ""
            write(path, before + "\n")
            git("add", "-A")
            git("commit", "-qm", "change")
            if simulation_needed(tree, base) != needed:
                failures.append(f"a change to {path}: expected needed={needed}")
        if not simulation_needed(tree, "0" * 40):
            failures.append("an unknown base must run the suites")
    return failures


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--self-test", action="store_true")
    mode.add_argument("--pathspecs", action="store_true")
    mode.add_argument("--simulation-needed", metavar="BASE")
    args = parser.parse_args()
    root = Path(os.path.realpath(__file__)).parent.parent

    if args.pathspecs:
        for path in path_filter((root / RUST_WORKFLOW).read_text(encoding="utf-8"), "pull_request"):
            print(f":(glob){path}")
        return 0
    if args.simulation_needed is not None:
        print("yes" if simulation_needed(root, args.simulation_needed) else "no")
        return 0

    problems = self_test(root) if args.self_test else check(root)
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        print("FAIL: " + ("the check misses a planted file" if args.self_test else "a path list misses an embedded file"), file=sys.stderr)
        return 1
    print("PASS: " + ("every planted file is caught" if args.self_test else "the path lists cover every embedded file"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
