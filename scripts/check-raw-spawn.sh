#!/usr/bin/env bash
# Guard the one subprocess runner: every process the agent's Rust code starts
# is built in crates/ados-proc (`Cmd` for a short command, `GroupChild` for a
# long-lived one), so every child gets a timeout, its own process group that a
# timeout or drop kills whole, and drained output pipes.
#
# Fails on any `Command::new` under crates/ outside crates/ados-proc, except:
#   - test code: a file under a `tests` directory, a file named `tests.rs` or
#     `*_tests.rs`, and `build.rs`;
#   - a file listed in scripts/raw-spawn-allow.txt with its reason. A listed
#     file that no longer spawns is itself a failure, so the list only shrinks.
#
# Usage:
#   scripts/check-raw-spawn.sh              # check the tree
#   scripts/check-raw-spawn.sh --self-test  # prove the check bites, then check
#
# Exit: 0 clean, 1 a raw spawn or a stale allow entry, 64 bad usage.
set -euo pipefail

cd "$(dirname "$0")/.."
allow_file=scripts/raw-spawn-allow.txt

# Every `Command::new` hit outside ados-proc and test code, as `path:line:text`.
# The files are the sources git tracks or would track (build output under the
# ignored crates/target is not source).
hits() {
    git ls-files -z --cached --others --exclude-standard -- 'crates/*.rs' |
        xargs -0 -r grep -nE '\bCommand::new' -- 2>/dev/null |
        grep -vE '^crates/ados-proc/|/tests/|tests\.rs:|/build\.rs:' || true
}

# The allowed paths: the first field of every non-comment line.
allowed() {
    grep -vE '^[[:space:]]*(#|$)' "$allow_file" | awk '{print $1}'
}

check() {
    local found allowed_paths fail=0
    found="$(hits)"
    allowed_paths="$(allowed)"
    while IFS= read -r hit; do
        [ -n "$hit" ] || continue
        if ! grep -qxF "${hit%%:*}" <<<"$allowed_paths"; then
            echo "raw spawn (build it with ados_proc::Cmd or GroupChild): $hit"
            fail=1
        fi
    done <<<"$found"
    while IFS= read -r path; do
        [ -n "$path" ] || continue
        if ! grep -q "^$path:" <<<"$found"; then
            echo "stale entry in $allow_file (no spawn left; delete it): $path"
            fail=1
        fi
    done <<<"$allowed_paths"
    return "$fail"
}

self_test() {
    local planted=crates/ados-supervisor/src/planted_raw_spawn.rs
    local planted_test=crates/ados-supervisor/src/planted_raw_spawn_tests.rs
    local fail=0 rc
    trap 'rm -f "$planted" "$planted_test"' RETURN
    # The clean tree must pass, or the planted failure below proves nothing.
    if ! check >/dev/null; then
        echo "SELF-TEST FAILED: the clean tree does not pass"
        fail=1
    fi
    printf 'fn f() { let _ = std::process::Command::new("true").status(); }\n' >"$planted"
    rc=0
    check >/dev/null || rc=$?
    if [ "$rc" -ne 1 ]; then
        echo "SELF-TEST FAILED: a planted production spawn exited $rc, expected 1"
        fail=1
    fi
    rm -f "$planted"
    printf 'fn f() { let _ = tokio::process::Command::new("true"); }\n' >"$planted_test"
    if ! check >/dev/null; then
        echo "SELF-TEST FAILED: a spawn in a *_tests.rs file was flagged"
        fail=1
    fi
    rm -f "$planted_test"
    if [ "$fail" -eq 0 ]; then
        echo "self-test: a planted spawn fails the check; test code passes"
    fi
    return "$fail"
}

case "${1:-}" in
    '') ;;
    --self-test) self_test ;;
    *)
        echo "usage: check-raw-spawn.sh [--self-test]" >&2
        exit 64
        ;;
esac

if check; then
    echo "check-raw-spawn: every process is started through ados-proc"
else
    exit 1
fi
