# AGENTS.md - ADOS Drone Agent

Agent instructions for ADOS Drone Agent, the open-source hybrid Rust/Python
agent for drone companion computers and ground-station Linux nodes. The Rust
workspace under `crates/` owns the flight-critical services; the Python runtime
under `src/ados/` owns AI and vision inference, the HAL bootstrap glue, the
plugin runtime, the SDK and the residual HTTP surface. The CLI, the installer,
HAL profiles and the plugin host each have a half on both sides, so check which
one you are in. Keep changes deterministic, typed, testable without hardware
and safe to apply through the normal install or upgrade path.

## Stack and Commands

- Rust stable, MSRV 1.93. The workspace manifest is `crates/Cargo.toml` (its
  `members` list is the crate set): run `cargo` from `crates/`; there is no
  manifest at the repository root.
- Python 3.11+, Click, Pydantic, Rich, structlog, systemd-oriented services.
  FastAPI is the residual HTTP surface behind the native front, not the primary
  API layer.
- Version source of truth: `src/ados/__init__.py`; bump it when a shipped
  behavior change is intended.

```bash
# Python half
pip install -e ".[dev]"
pytest [tests/path/to/test_file.py [-k test_name]]
ruff check .                         # or scoped: ruff check src/ados/path tests/path
mypy src/ados/<touched-module>
ados status; ados --help

# Rust half, from crates/
cd crates
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings   # or -p <crate>
cargo test [-p <crate>]
cargo build --release --all-features

# The two long simulation suites are `test = false`; plain `cargo test` skips
# them. Run them when you touch the pilot or the planner (CI runs them for a
# change to what they are built from, on every release tag and weekly):
CARGO_PROFILE_DEV_OPT_LEVEL=3 cargo test -p ados-pilot --test dst
CARGO_PROFILE_DEV_OPT_LEVEL=3 cargo test -p ados-planning --test forest
```

- `ruff check .` is clean and is the lint gate; `vendor/` is excluded because
  it carries third-party driver and radio sources verbatim. Whole-tree
  `mypy src` has a large pre-existing backlog: type-check the modules you
  touched and never treat the full run as a gate.
- `uv.lock` is tracked: a `uv sync` or `uv run` that rewrites it is a lock
  change to review, not a side effect. Use `python3` for one-off scripts.

## Architecture

Crate and module map: `CONTRIBUTING.md` § Architecture Overview. Fixed points:

- `crates/ados-control/` is the native front on `:8080`; `src/ados/api/` is the
  residual surface behind it.
- `crates/ados-protocol/contracts.toml` holds the wire contracts and their
  version registry; generated Rust, Python and TypeScript types are asserted
  against it.
- Capture, Reconstruct and Navigation (`com.altnautica.capture`,
  `com.altnautica.reconstruct`, `com.altnautica.navigation`) are extensions,
  not core.
- `crates/ados-sensorhub/` is `no_std`, MIT only and dependency-free, because
  the hub firmware and the simulator link it.
- The dashboard and cockpit SPAs (`dashboard/`, `cockpit/`, shared
  `web-shared/`; one npm workspace, `npm install` at the repo root) ship as
  committed bundles in `src/ados/{dashboard,cockpit}/static/`.
- `docs/api-surface.md` is the generated table of every HTTP route and which
  half serves it: regenerate with `scripts/gen-api-surface.py`, never
  hand-edit. A crate test fails when the native section drifts from the router,
  and `scripts/check-api-surface.py` fails when a client calls a path the table
  does not carry.
- Keep files near 300 lines (generated files, fixtures, data tables and vendored
  code excepted).

## Coding Rules

- Public API boundaries use Pydantic models, not loose dictionaries.
- Hardware-aware code is mockable and deterministic in tests; detection
  degrades cleanly when optional devices are absent, and services start without
  them.
- CLI commands are idempotent where practical and safe over SSH. Use the `ados`
  CLI before raw shell when a command exists.
- Plugin and extension code enforces declared permissions before handler logic
  runs.
- Config migration and installer changes are repeatable: a manual follow-up
  command after setup is an installer or agent bug.
- Prefer explicit errors and structured logs that help operators diagnose state
  without exposing environment-specific details.
- Operator-visible state, settings and actions have five surfaces: the web
  dashboard (`dashboard/src/`), the cockpit and HDMI kiosk (`cockpit/src/`),
  the terminal UI (`crates/ados-tui/`), Mission Control's node settings, and
  the Android GCS. A change that adds, renames or removes one updates every
  surface that shows it in the same change, or states why a surface is left out.

## Runtime and Deployment

- Changes reach installed nodes only through the install or upgrade path. Read
  logs, service status and health output, then put the fix back into source;
  never patch installed files under `/opt`, `/etc` or systemd unit directories.
- Service, installer and HAL changes fail safely when dependencies, devices,
  interfaces or permissions are unavailable.
- To test on a device before a release, cross-build aarch64 locally
  (`cargo zigbuild --release --target aarch64-unknown-linux-musl`, the same
  commands CI runs) and install with `ados-installer --artifacts <dir>`: each
  `<asset>-aarch64` with its `<asset>-aarch64.sha256` beside it. Local artifacts
  need no signature; any asset missing from the directory comes from the
  release.

## Published Crates

Every member of `crates/` whose manifest does not say `publish = false` is
published on crates.io under `MIT OR Apache-2.0` (`ados-sensorhub` MIT only;
each crate carries `LICENSE-MIT` and `LICENSE-APACHE`); the rest of the
repository is GPL-3.0-or-later. Any change to a file a published crate packages
needs a version bump in the same change, and `bash scripts/check-crates.sh`
(Linux) must pass. Versioning, dependency, packaging and docs rules:
`crates/README.md` § Versioning and § Rules for changing a published crate.

## Verification

- CLI behavior: Click tests, the focused pytest target, and a bounded
  `ados ... --help` smoke. API routes: request and response models plus failure
  paths. Services, config migration, installer, HAL and plugin permissions:
  deterministic tests around the touched behavior; hardware-adjacent changes
  test the no-hardware fallback.
- Typed Python: `ruff check .` and `mypy src/ados/<touched-module>` when the
  change touches shared types, public APIs, services or plugin contracts.
- Rust: from `crates/`, `cargo fmt --check`, `cargo clippy -p <crate>
  --all-targets -- -D warnings` and `cargo test -p <crate>`. A wire contract or
  capability change also needs `cargo test -p ados-protocol` and the codegen
  drift check.
- Before finalizing, run `git diff --check` and report skipped checks.
- Cross-repo: API, telemetry, health and capability changes may need Mission
  Control handling and regenerated client types; setup, CLI, config and
  troubleshooting changes may need the public Documentation; plugin host or
  permission changes need ADOSExtensions manifest and SDK compatibility checks.

## Working in the Open

This is a public repository: every commit, diff and branch is visible once
pushed and stays in history. Review what a change contains before committing.

- No secrets (keys, tokens, passwords, certificates, `.env` files); generated
  secrets live only in gitignored files, and a committed secret is rotated.
- No real deployment detail (hostnames, IPs, tunnel names, device ids, account
  names); use `example-oem`, `cloud.example.com`, `192.168.1.50`,
  `mycompany-fleet`.
- No other people's data: personal names, emails, customer or employer names,
  real flight logs, GPS traces or raw log dumps. Fixtures, `parametrize`
  tables, sample YAML and JSON, HAL board profiles and systemd unit
  descriptions are published too.
- Third-party source is vendored with its license intact, never pasted into our
  modules. Keep contributions technical: no commercial, pricing or roadmap
  commentary. Comments, log strings, commit messages and PR titles stay bland
  and factual.
