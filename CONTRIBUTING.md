# Contributing to ADOS Drone Agent

Thanks for your interest in contributing to the ADOS Drone Agent. This document covers the development setup, code style, and contribution process.

## Development Setup

### Prerequisites

- Python 3.11 or later
- A Linux SBC (Raspberry Pi CM4/CM5, Jetson Nano, or similar) for testing
- ArduPilot SITL (optional, for simulation without hardware)

### Install

```bash
git clone https://github.com/altnautica/ADOSDroneAgent.git
cd ADOSDroneAgent
python -m venv .venv
source .venv/bin/activate
pip install -e ".[dev]"
```

### Running Tests

```bash
pytest
```

### Linting and Formatting

We use Ruff for linting and Black for formatting.

```bash
ruff check .
black .
mypy src/
```

## Developing on macOS, Windows or Linux

The agent runs on Linux, but you can develop it on any of the three desktop systems.

- **Rust crates.** `cargo build`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` work on macOS, Windows and Linux (run them from `crates/`). The Linux-only services still compile elsewhere; the binary prints that it runs only on Linux and exits with status 2.
- **Linux-only code.** Code behind `cfg(target_os = "linux")` is compiled and tested by CI. To lint it locally on macOS or Windows, install [zig](https://ziglang.org/download/) and `cargo install --locked cargo-zigbuild`, add the target with `rustup target add aarch64-unknown-linux-musl`, then run from `crates/`:

  ```bash
  cargo zigbuild clippy --target aarch64-unknown-linux-musl --workspace --all-targets -- -D warnings
  ```

- **Python tests.** Tests that need a POSIX host (Unix sockets, `fcntl`, file modes, `/sys` and `/run` paths, shell scripts) carry the `posix` marker and are skipped on Windows. On Windows the virtual environment's interpreter is `.venv\Scripts\python`.
- **Windows.** Install [Git for Windows](https://git-scm.com/download/win): several scripts run under `bash`. The repository pins shell scripts to LF line endings, so they run unchanged.
- **Hardware.** Tests against radios, cameras, GPIO and flight controllers still need a Linux SBC.

## Code Style

- **Formatter:** Black (default settings, 100 char line length)
- **Linter:** Ruff (E, F, I, N, W, UP rules)
- **Type checker:** mypy (strict mode)
- **Docstrings:** Google style
- **Imports:** sorted by isort (via Ruff)

## Pull Request Process

1. Fork the repository
2. Create a feature branch (`git checkout -b feature/your-feature`)
3. Make your changes
4. Run the test suite (`pytest`)
5. Run linting (`ruff check . && mypy src/`)
6. Commit with a clear message describing the change
7. Push to your fork and open a Pull Request

### PR Guidelines

- Keep PRs focused on a single change
- Include tests for new functionality
- Update documentation if behavior changes
- Reference any related issues in the PR description

## Issue Templates

When opening an issue, please include:

- **Bug reports:** Steps to reproduce, expected behavior, actual behavior, hardware/OS info
- **Feature requests:** Use case description, proposed solution (if any), alternatives considered

## Architecture Overview

The agent is a hybrid Rust/Python systemd-managed process supervisor with
modular services. Long-running and safety-critical services (process
supervision, MAVLink routing, video pipeline, the HTTP front on `:8080`,
networking, remote access, radio/WFB, display/HID) run as native Rust services.
Python handles AI/ML inference, the board profiles, the plugin runtime and the
SDK.

Rust, under `crates/` (members listed in `crates/Cargo.toml`; the publishable
library crates are listed in `crates/README.md`). The flight-critical path:

- Service supervision: `crates/ados-supervisor/`
- MAVLink routing: `crates/ados-mavlink-router/`
- Video pipeline: `crates/ados-video/`
- Radio and link control: `crates/ados-radio/`; the link facts other services
  need are `crates/ados-link-model/`
- HTTP control surface, the native front on `:8080`: `crates/ados-control/`
- Logging and telemetry store: `crates/ados-logd/`
- Networking: `crates/ados-net/`, `crates/ados-macpin/`
- Remote access over Tailscale: `crates/ados-tailscale/`
- Ground-station link and mesh: `crates/ados-groundlink/`
- Installer: `crates/ados-installer/`
- Plugin host: `crates/ados-plugin-host/`
- Vision engine: `crates/ados-vision-engine/`; the tracker, YOLO decoding
  and re-identification are `crates/ados-vision/`; the model registry, the
  downloads and the detector selection are `crates/ados-vision-models/`
- Perception offload tier decision: `crates/ados-offload/`. Capture
  (`com.altnautica.capture`), Reconstruct (`com.altnautica.reconstruct`: the
  compute node and offload sessions) and Navigation
  (`com.altnautica.navigation`: pose, LiDAR, live map) are extensions, not core.
- Swarm: `crates/ados-swarm/` (published control laws), `crates/ados-swarmbus/`;
  the onboard control loop lives in
  `crates/ados-mavlink-router/src/connection/swarm_setpoint/`
- On-board command authority: `crates/ados-pilot/` (operator sticks, skills,
  gotos, swarm goals and guided setpoints to the flight controller);
  obstacle-aware motion planning and trajectory optimisation in
  `crates/ados-planning/`
- Service time: `crates/ados-time/` (a service's clock from the node config and
  the simulation clock feed)
- Service entry points: `crates/ados-service/` (logging, readiness and watchdog
  notify, stop signals). No crate depends on a daemon's crate; the exceptions
  are listed with a reason in `scripts/daemon-deps-allow.txt`
- Process and terminal primitives: `crates/ados-proc/` (process-group child
  ownership and the bounded command runner every subprocess wrapper uses),
  `crates/ados-term/` (terminal UI toolkit for the installer)
- Peripherals: `crates/ados-crsf/` (codec in `crates/ados-crsf-codec/`),
  `crates/ados-display/` (OLED and framebuffer output in
  `crates/ados-display-driver/`), `crates/ados-hid/` (touch, buttons and
  encoder state machines in `crates/ados-hmi/`), `crates/ados-gpio/`,
  `crates/ados-hal-probe/`
- Shared: `crates/ados-protocol/` (wire contracts and their version
  registry, `contracts.toml`), `crates/ados-config/`, `crates/ados-sdk/`,
  `crates/ados-capabilities-codegen/`, `crates/ados-config-tunnel/`
  (chunking in `crates/ados-mavlink-tunnel/`), `crates/ados-tui/`
- LoRa: `crates/ados-lora-service/` (the lane service), `crates/ados-lora/`
  (band plans and the transmit governor)
- Sensor hub wire protocol: `crates/ados-sensorhub/` (`no_std`, MIT only,
  because the hub firmware and the simulator link it; keep it
  dependency-free)
- Sensor bus and time: `crates/ados-sensorbus/` (the `sensors.sock` frame
  codec, broker, clients, with the vendored MIT capture contract
  `.proto`/schema files), `crates/ados-clock-service/` (brokers the bus,
  owns the host timebase), `crates/ados-clock/` (clock-fit math and the
  chrony sink), `crates/ados-sensorhub-service/` (sensor hub host side),
  `crates/ados-gnss/` (GNSS receivers, PPS, RTK base), `crates/ados-positioning/`
  (UBX/NMEA/RTCM3 stream split, VALSET, survey-in), `crates/ados-rtcm/`
  (RTCM3 framing and `GPS_RTCM_DATA` fragmentation)

Python, under `src/ados/`:

- CLI: `src/ados/cli/`
- Core runtime: `src/ados/core/` (config writer, paths)
- Services: `src/ados/services/`; ground-station services:
  `src/ados/services/ground_station/`
- Board profiles: `src/ados/hal/boards/` (their schema is
  `tests/board_profile_schema/`)
- Built-in plugins and runner: `src/ados/plugins/`
- SDK and test helpers: `src/ados/sdk/`
- Dashboard and cockpit SPAs: source in `dashboard/`, `cockpit/` and
  `web-shared/` (the `@ados/web-shared` package both import; one npm
  workspace, `npm install` at the repo root); committed bundles in
  `src/ados/{dashboard,cockpit}/static/`
- Data files (plugin catalog, param metadata): `src/ados/data/`
- Tests: `tests/`

Each service runs as a systemd unit. Plugins extend functionality via Python or
Rust entry points through the plugin host.

## License

By contributing, you agree that your contributions will be licensed under the GPLv3 license.

## Community

- GitHub Issues: [altnautica/ADOSDroneAgent/issues](https://github.com/altnautica/ADOSDroneAgent/issues)
- Discord: [discord.gg/uxbvuD4d5q](https://discord.gg/uxbvuD4d5q)
- ArduPilot Discuss: [discuss.ardupilot.org](https://discuss.ardupilot.org/)
