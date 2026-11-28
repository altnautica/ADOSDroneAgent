#!/usr/bin/env bash
# Build the browser dashboard SPA and stage the output as the committed
# bundle the agent serves.
#
# Usage:
#   scripts/build-dashboard.sh
#
# The Vite build outputs to ADOSDroneAgent/dashboard/dist/. This script
# clears src/ados/dashboard/static/ and copies the build output in. That
# directory is committed: both install channels carry it in the source tree
# (the edge clone, the stable release's deploy bundle), and the installer's
# ui_bundles step stages it into /opt/ados/share/dashboard, where ados-control
# serves it. Commit the output with every change under dashboard/src/.
#
# Exits 0 on success, non-zero on failure.

set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
dashboard_src="${repo_root}/dashboard"
stage_dir="${repo_root}/src/ados/dashboard/static"

if [ ! -d "${dashboard_src}" ]; then
    echo "[build-dashboard] dashboard/ directory not found at ${dashboard_src}" >&2
    exit 1
fi

if ! command -v npm >/dev/null 2>&1; then
    echo "[build-dashboard] npm is required to build the dashboard but was not found on PATH." >&2
    exit 1
fi

# One npm workspace (web-shared, dashboard, cockpit) with its lockfile at the
# repo root; the dashboard imports web-shared as the @ados/web-shared package.
echo "[build-dashboard] installing workspace dependencies"
( cd "${repo_root}" && npm ci --no-audit --no-fund )

echo "[build-dashboard] building production bundle"
( cd "${dashboard_src}" && npm run build )

if [ ! -f "${dashboard_src}/dist/index.html" ]; then
    echo "[build-dashboard] vite build did not produce dist/index.html" >&2
    exit 1
fi

echo "[build-dashboard] staging dist into ${stage_dir}"
rm -rf "${stage_dir}"
mkdir -p "${stage_dir}"
cp -R "${dashboard_src}/dist/." "${stage_dir}/"

echo "[build-dashboard] done. ${stage_dir} now contains:"
ls -la "${stage_dir}" | head -20
