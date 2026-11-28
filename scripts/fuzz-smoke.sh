#!/usr/bin/env bash
# Smoke run of every cargo-fuzz target in fuzz/: each target fuzzes for a fixed
# time and the script fails on the first crash, panic or failed invariant.
#
# Two ways to build the targets:
#
#   nightly  `cargo +nightly fuzz run` with AddressSanitizer. Needs the nightly
#            toolchain and cargo-fuzz (`cargo install cargo-fuzz`). Used when
#            both are present, and by the scheduled deep-tests workflow.
#   stable   the same libFuzzer harness built with stable rustc's
#            sanitizer-coverage flags (`-Cpasses=sancov-module`) and no
#            AddressSanitizer, which is nightly-only. Coverage-guided like the
#            nightly build; it misses only memory errors in `unsafe` code.
#
# Usage:
#   scripts/fuzz-smoke.sh                  # every target, 30 s each
#   scripts/fuzz-smoke.sh <target>...      # only these targets
#   FUZZ_SECONDS=120 scripts/fuzz-smoke.sh # longer run per target
#   FUZZ_TOOLCHAIN=stable|nightly          # force a build (default: nightly
#                                          # when available, else stable)
#
# A crashing input is written to fuzz/artifacts/<target>/; replay it with
# `<binary> <file>` (stable) or `cargo +nightly fuzz run <target> <file>`.
#
# Exit: 0 every target ran clean, 1 a target failed, 64 bad usage.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fuzz_dir="$root/fuzz"
seconds="${FUZZ_SECONDS:-30}"

all_targets=(
  mavlink_frames
  crsf_parse_frame
  rtcm3_splitter
  mavlink_tunnel_reassembly
  positioning_splitter
  lora_frame
  msp_response_sniffer
)

if [ "$#" -gt 0 ]; then
  targets=("$@")
  for t in "${targets[@]}"; do
    if [ ! -f "$fuzz_dir/fuzz_targets/$t.rs" ]; then
      echo "unknown fuzz target: $t (known: ${all_targets[*]})" >&2
      exit 64
    fi
  done
else
  targets=("${all_targets[@]}")
fi

toolchain="${FUZZ_TOOLCHAIN:-}"
if [ -z "$toolchain" ]; then
  if rustup toolchain list 2>/dev/null | grep -q '^nightly' && cargo +nightly fuzz --version >/dev/null 2>&1; then
    toolchain=nightly
  else
    toolchain=stable
    echo "NOTICE: nightly or cargo-fuzz is missing; building with stable sanitizer-coverage and no AddressSanitizer."
  fi
fi

cd "$fuzz_dir"

case "$toolchain" in
  nightly)
    for t in "${targets[@]}"; do
      echo "== $t (${seconds}s, nightly, asan)"
      cargo +nightly fuzz run "$t" -- -max_total_time="$seconds" -rss_limit_mb=0 -malloc_limit_mb=2048
    done
    ;;
  stable)
    host="$(rustc -vV | sed -n 's/^host: //p')"
    # --target keeps these flags off build scripts and proc macros, which
    # cannot link the coverage callbacks.
    export CARGO_TARGET_DIR="$fuzz_dir/target/stable-sancov"
    export RUSTFLAGS="--cfg fuzzing -Cpasses=sancov-module \
-Cllvm-args=-sanitizer-coverage-level=4 \
-Cllvm-args=-sanitizer-coverage-inline-8bit-counters \
-Cllvm-args=-sanitizer-coverage-pc-table \
-Cllvm-args=-sanitizer-coverage-trace-compares \
-Cdebug-assertions -Coverflow-checks"
    bins=()
    for t in "${targets[@]}"; do bins+=(--bin "$t"); done
    cargo build --release --locked --target "$host" "${bins[@]}"
    for t in "${targets[@]}"; do
      echo "== $t (${seconds}s, stable)"
      mkdir -p "corpus/$t" "artifacts/$t"
      # The RSS check reads the inherited peak of the parent process, so it is
      # off; the malloc limit still catches a runaway allocation.
      "$CARGO_TARGET_DIR/$host/release/$t" "corpus/$t" \
        -max_total_time="$seconds" -rss_limit_mb=0 -malloc_limit_mb=2048 \
        -artifact_prefix="artifacts/$t/" -print_final_stats=0
    done
    ;;
  *)
    echo "FUZZ_TOOLCHAIN must be stable or nightly, got: $toolchain" >&2
    exit 64
    ;;
esac

echo "fuzz smoke: ${#targets[@]} target(s) clean"
