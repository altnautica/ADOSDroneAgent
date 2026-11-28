#!/usr/bin/env python3
"""Ratchet the size of every Python source file under ``src/ados/``.

A file's size is its total line count.

- A file at or under ``LIMIT`` lines passes.
- A file over ``LIMIT`` must be listed in ``.py-size-baseline`` (repo root)
  and may not grow past its recorded count. Shrinking is always fine;
  ``--update`` lowers the recorded counts (and drops files that fell under the
  limit).
- Generated files (``*_generated.py``) are exempt: their size follows the data
  they encode.

    python3 scripts/check-py-size.py             # check, exit 1 on a violation
    python3 scripts/check-py-size.py --update    # lower the baseline
    python3 scripts/check-py-size.py --self-test # prove the check catches growth

``--update`` never raises a recorded count and never adds a new file: growth is
fixed by splitting the file, not by editing the baseline.
"""

from __future__ import annotations

import argparse
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ROOT = REPO / "src" / "ados"
BASELINE = REPO / ".py-size-baseline"
LIMIT = 500


def is_generated(rel: Path) -> bool:
    return rel.name.endswith("_generated.py")


def sources(root: Path) -> dict[str, int]:
    out: dict[str, int] = {}
    for path in sorted(root.rglob("*.py")):
        rel = path.relative_to(root)
        if "__pycache__" in rel.parts or is_generated(rel):
            continue
        with path.open("rb") as f:
            out[rel.as_posix()] = sum(1 for _ in f)
    return out


def read_baseline(path: Path) -> dict[str, int]:
    out: dict[str, int] = {}
    if not path.is_file():
        return out
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        count, rel = line.split(None, 1)
        out[rel] = int(count)
    return out


def write_baseline(path: Path, counts: dict[str, int]) -> None:
    lines = [
        "# Python files over the size limit, with their line count. A listed file",
        f"# may shrink but never grow; an unlisted file must stay at or under {LIMIT}",
        "# lines. Maintained by scripts/check-py-size.py.",
    ]
    lines += [f"{counts[rel]} {rel}" for rel in sorted(counts)]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")


def check(current: dict[str, int], baseline: dict[str, int]) -> list[str]:
    errors = []
    for rel, count in current.items():
        if count <= LIMIT:
            continue
        allowed = baseline.get(rel)
        if allowed is None:
            errors.append(f"{rel}: {count} lines, limit {LIMIT} (new or unlisted file)")
        elif count > allowed:
            errors.append(f"{rel}: {count} lines, baseline {allowed} (grew by {count - allowed})")
    return errors


def self_test() -> int:
    """Plant a clean tree, a grown baselined file and a new oversize file."""
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        (root / "pkg").mkdir()
        (root / "small.py").write_text("x = 1\n" * LIMIT)
        (root / "pkg" / "big.py").write_text("x = 1\n" * 600)
        (root / "pkg" / "_tables_generated.py").write_text("x = 1\n" * 900)
        baseline = {"pkg/big.py": 600}
        cases = []
        cases.append(("clean tree", check(sources(root), baseline), []))
        (root / "pkg" / "big.py").write_text("x = 1\n" * 601)
        cases.append(
            ("growth", check(sources(root), baseline), ["pkg/big.py: 601 lines, baseline 600 (grew by 1)"])
        )
        (root / "pkg" / "big.py").write_text("x = 1\n" * 600)
        (root / "planted.py").write_text("x = 1\n" * (LIMIT + 1))
        cases.append(
            (
                "new oversize file",
                check(sources(root), baseline),
                [f"planted.py: {LIMIT + 1} lines, limit {LIMIT} (new or unlisted file)"],
            )
        )
    for name, got, want in cases:
        if got != want:
            print(f"self-test FAILED ({name}): {got!r} != {want!r}")
            return 1
    print("self-test ok")
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--update", action="store_true", help="lower the baseline to current counts")
    ap.add_argument("--self-test", action="store_true", help="prove the check catches growth")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()

    current = sources(ROOT)
    baseline = read_baseline(BASELINE)

    if args.update:
        kept = {rel: min(count, baseline[rel]) for rel, count in current.items() if count > LIMIT and rel in baseline}
        write_baseline(BASELINE, kept)
        print(f"baseline: {len(kept)} file(s) over {LIMIT} lines recorded")
        errors = check(current, kept)
        for e in errors:
            print(f"  {e}")
        return 1 if errors else 0

    errors = check(current, baseline)
    if errors:
        print(f"{len(errors)} Python file(s) over the size ratchet:\n")
        for e in errors:
            print(f"  {e}")
        print(f"\nSplit the file. New files stay at or under {LIMIT} lines.")
        return 1
    print(f"PASS: {len(current)} Python files within the size ratchet ({len(baseline)} baselined)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
