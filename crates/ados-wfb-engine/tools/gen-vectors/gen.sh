#!/usr/bin/env bash
# Regenerates tests/fixtures/*.json for ados-wfb-engine.
# Needs zig (C compiler for the FEC driver) and uv (runs the crypto script
# against PyNaCl, which binds libsodium). Run from any directory.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
crate="$(cd "$here/../.." && pwd)"
repo="$(cd "$crate/../.." && pwd)"
wfb_src="$repo/vendor/wfb-ng/src"
fixtures="$crate/tests/fixtures"
build="$(mktemp -d)"
trap 'rm -rf "$build"' EXIT

mkdir -p "$fixtures"

# zfex.c calls alloca() without including its header; map it to the builtin.
# The .exe suffix is harmless on Unix and required by Windows shells.
zig cc -O2 -std=c11 -Dalloca=__builtin_alloca -I "$wfb_src" \
  "$here/gen_fec.c" "$wfb_src/zfex.c" -o "$build/gen_fec.exe"
"$build/gen_fec.exe" > "$fixtures/fec.json"
uv run --no-project --with pynacl==1.6.2 python "$here/gen_crypto.py" \
  --services "$repo/vendor/wfb-ng/wfb_ng/services.py" \
  --out "$fixtures"
