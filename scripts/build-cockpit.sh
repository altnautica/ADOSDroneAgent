#!/usr/bin/env bash
# Build the on-screen ground-station cockpit SPA and stage the output as the
# committed bundle the agent serves.
#
# Usage:
#   scripts/build-cockpit.sh
#
# The Vite build outputs to ADOSDroneAgent/cockpit/dist/. This script clears
# src/ados/cockpit/static/ and copies the build output in. That directory is
# committed: both install channels carry it in the source tree (the edge
# clone, the stable release's deploy bundle), and the installer's ui_bundles
# step stages it into /opt/ados/share/cockpit, where ados-control serves it.
# This is a separate bundle from the laptop dashboard
# (scripts/build-dashboard.sh); touching one does not require the other.
#
# Exits 0 on success, non-zero on failure.

set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
cockpit_src="${repo_root}/cockpit"
stage_dir="${repo_root}/src/ados/cockpit/static"

if [ ! -d "${cockpit_src}" ]; then
    echo "[build-cockpit] cockpit/ directory not found at ${cockpit_src}" >&2
    exit 1
fi

if ! command -v npm >/dev/null 2>&1; then
    echo "[build-cockpit] npm is required to build the cockpit but was not found on PATH." >&2
    exit 1
fi

# One npm workspace (web-shared, dashboard, cockpit) with its lockfile at the
# repo root; the cockpit imports web-shared as the @ados/web-shared package.
echo "[build-cockpit] installing workspace dependencies"
( cd "${repo_root}" && npm ci --no-audit --no-fund )

echo "[build-cockpit] building production bundle"
( cd "${cockpit_src}" && npm run build )

if [ ! -f "${cockpit_src}/dist/index.html" ]; then
    echo "[build-cockpit] vite build did not produce dist/index.html" >&2
    exit 1
fi

echo "[build-cockpit] staging dist into ${stage_dir}"
rm -rf "${stage_dir}"
mkdir -p "${stage_dir}"
cp -R "${cockpit_src}/dist/." "${stage_dir}/"

echo "[build-cockpit] done. ${stage_dir} now contains:"
ls -la "${stage_dir}" | head -20
