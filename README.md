<p align="center">
  <a href="https://altnautica.com">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset=".github/assets/brand/altnautica-wordmark-dark.svg">
      <img src=".github/assets/brand/altnautica-wordmark-light.svg" alt="Altnautica" width="240">
    </picture>
  </a>
</p>
<h1 align="center">ADOS Drone Agent</h1>
<p align="center"><em>Open-source onboard agent for software-defined drones. Long-range data link. HD video. Full remote control.</em></p>
<p align="center"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/License-GPL--3.0--or--later-green.svg"> <img alt="Rust + Python" src="https://img.shields.io/badge/Core-Rust%20%2B%20Python-blue.svg"> <a href="https://discord.gg/uxbvuD4d5q"><img alt="Discord" src="https://img.shields.io/badge/Discord-Join-5865F2.svg"></a></p>
<p align="center">
  <strong><a href="https://github.com/altnautica/ADOSMissionControlGCS">Mission Control</a></strong> |
  <strong><a href="https://github.com/altnautica/ADOSDroneAgent">Drone Agent</a></strong> |
  <strong><a href="https://github.com/altnautica/ADOSAndroidGCS">Android GCS</a></strong> |
  <strong><a href="https://github.com/altnautica/ADOSExtensions">Extensions</a></strong> |
  <strong><a href="https://github.com/altnautica/ADOS-MCP">MCP</a></strong> |
  <strong><a href="https://github.com/altnautica/ADOSDroneAgent/tree/main/crates#published-crates">Rust crates</a></strong> |
  <strong><a href="https://docs.altnautica.com">Docs</a></strong> |
  <strong><a href="https://altnautica.com">Website</a></strong> |
  <strong><a href="https://discord.gg/uxbvuD4d5q">Discord</a></strong>
</p>

<p align="center"><a href="#quick-start">Install</a> · <a href="https://docs.altnautica.com/drone-agent/overview">Docs</a> · <a href="https://github.com/altnautica/ADOSDroneAgent/issues">Issues</a></p>

https://github.com/user-attachments/assets/09f265f4-b692-468a-a170-2be2d8525ae7

<p align="center">
  <picture>
      <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/drone-brain-dark.webp">
      <img src=".github/assets/scenes/drone-brain-light.webp" alt="ADOS Drone Agent on a companion computer" width="100%">
    </picture>
</p>

ADOS Drone Agent turns the companion computer next to your flight controller into the drone's onboard brain. It reads MAVLink off the FC and routes it to every ground station at once, streams HD video over a long-range radio link or the internet, runs onboard vision when you turn it on, and hosts the extensions that add sensors, behaviors and navigation. The same software runs on the ground as the ADOS Ground Agent, the receiving end of the radio link.

It is the onboard half of ADOS, an open-source platform for software-defined drones, and it is built to be extended: through signed extensions, a Rust plugin SDK and published Rust crates. The flight-critical paths are native Rust. AI, vision inference and Python plugins run in Python.

## Quick Start

Deploy to a companion computer (Raspberry Pi, Radxa, Jetson, and similar ARM64 Linux boards):

```bash
curl -sSL https://raw.githubusercontent.com/altnautica/ADOSDroneAgent/main/scripts/install.sh | sudo bash
```

Root is required. The one-line bootstrap fetches and verifies a prebuilt Rust installer, which places the native Rust service binaries, provisions a Python virtualenv for the feature services, configures the systemd units, and starts the setup webapp on the device.

After install, SSH into the node and run:

```bash
ados
```

The terminal status page shows the local setup URL, LAN or hotspot URLs, MAVLink state, video state, services, and remote-access state.

### System Requirements

| Requirement | Minimum | Recommended |
|-------------|---------|-------------|
| OS | Linux with systemd (ARM64 or x86_64) | Raspberry Pi OS, Debian, Ubuntu, Armbian |
| RAM | 1 GB | 2 GB+ |
| Storage | 500 MB | 2 GB+ |
| Python | 3.11+ | 3.12 |
| FC connection | Serial (UART or USB) | UART at 921600 baud |

Also runs on macOS for local development (the installer points you to `cargo` there). Boards with less than 1 GB of RAM are not supported by the standard profile.

---

## Features

### The agent's own dashboard

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/drone-home-dark.webp">
        <img src=".github/assets/screens/drone-home-light.webp" alt="Agent home" width="100%">
      </picture><br>
      <sub>Home: services, link state and system resources. <a href="https://docs.altnautica.com/drone-agent/dashboard-home">Docs</a></sub>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/drone-telemetry-dark.webp">
        <img src=".github/assets/screens/drone-telemetry-light.webp" alt="Telemetry" width="100%">
      </picture><br>
      <sub>Live flight controller telemetry. <a href="https://docs.altnautica.com/drone-agent/dashboard-telemetry">Docs</a></sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/drone-video-dark.webp">
        <img src=".github/assets/screens/drone-video-light.webp" alt="Video" width="100%">
      </picture><br>
      <sub>HD video pipeline status and preview. <a href="https://docs.altnautica.com/drone-agent/dashboard-video">Docs</a></sub>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/ground-home-dark.webp">
        <img src=".github/assets/screens/ground-home-light.webp" alt="Ground node home" width="100%">
      </picture><br>
      <sub>The same agent in its ground-station profile. <a href="https://docs.altnautica.com/ground-agent/dashboard-overview">Docs</a></sub>
    </td>
  </tr>
</table>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/drone-params-dark.webp">
    <img src=".github/assets/screens/drone-params-light.webp" alt="Parameter editor" width="100%">
  </picture><br>
  <sub>Search, edit and save flight controller parameters. Writes are blocked while the vehicle is armed.</sub>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/drone-video-link-dark.webp">
    <img src=".github/assets/screens/drone-video-link-light.webp" alt="Video link settings" width="100%">
  </picture><br>
  <sub>Video link: encoder, radio state and link tuning (preset, error correction, rate). <a href="https://docs.altnautica.com/drone-agent/dashboard-video">Docs</a></sub>
</p>

### The same agent in Mission Control

<p align="center">
  <img src=".github/assets/loops/gcs-fleet.gif" alt="The fleet view in Mission Control" width="100%"><br>
  <sub>The fleet view: every node, how it is reached (LAN, Tailscale or radio relay) and its live state. <a href="https://docs.altnautica.com/mission-control/nodes-fleet-view">Docs</a></sub>
</p>

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/gcs-node-overview-dark.webp">
        <img src=".github/assets/screens/gcs-node-overview-light.webp" alt="Node overview in Mission Control" width="100%">
      </picture><br>
      <sub>Node overview: resources, services, live logs and parameters. <a href="https://docs.altnautica.com/mission-control/nodes-fleet-view">Docs</a></sub>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/gcs-fleet-nodes-dark.webp">
        <img src=".github/assets/screens/gcs-fleet-nodes-light.webp" alt="Fleet nodes in Mission Control" width="100%">
      </picture><br>
      <sub>Every paired agent in the fleet. <a href="https://docs.altnautica.com/mission-control/nodes-fleet-view">Docs</a></sub>
    </td>
  </tr>
</table>

### Extensions

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/screens/drone-plugins-catalog-dark.webp">
    <img src=".github/assets/screens/drone-plugins-catalog-light.webp" alt="Plugin catalog" width="100%">
  </picture><br>
  <sub>Install signed plugins from the catalog. <a href="https://docs.altnautica.com/drone-agent/dashboard-extensions">Docs</a></sub>
</p>

### On the ground and in the air

<table>
  <tr>
    <td width="33%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/ground-node-dark.webp">
        <img src=".github/assets/scenes/ground-node-light.webp" alt="Ground node" width="100%">
      </picture><br>
      <sub>A ground node running the Ground Agent profile. <a href="https://docs.altnautica.com/ground-agent/dashboard-overview">Docs</a></sub>
    </td>
    <td width="33%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/video-link-dark.webp">
        <img src=".github/assets/scenes/video-link-light.webp" alt="Video link" width="100%">
      </picture><br>
      <sub>Long-range WFB-ng video and telemetry link. <a href="https://docs.altnautica.com/drone-agent/wfb-ng">Docs</a></sub>
    </td>
    <td width="33%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/mesh-dark.webp">
        <img src=".github/assets/scenes/mesh-light.webp" alt="Ground mesh" width="100%">
      </picture><br>
      <sub>Two or three ground nodes form a receive mesh. <a href="https://docs.altnautica.com/ground-agent/mesh-overview">Docs</a></sub>
    </td>
  </tr>
</table>

## Terminal console

Run `ados` on the device, or `ados-tui --host <host>` from another machine, and you get a full console for the agent in the terminal. Nine tabs cover the vehicle, the radio and LoRa link, video, flight controller parameters (stage, write, import and export), extensions with their permissions, live logs, services and peripherals, and every setting from Wi-Fi to MCP tokens. A ground station adds a Fleet tab: every drone it hosts with its link, video and detections, and the join file that lets new drones in. A command palette (`Ctrl+K`) jumps to any page or setting, and the console ships with four colour themes.

<p align="center">
  <img src=".github/assets/loops/tui-tour.gif" alt="A tour of the ADOS terminal console" width="100%">
</p>

<table>
  <tr>
    <td width="50%">
      <img src=".github/assets/tui/vehicle.webp" alt="Vehicle tab" width="100%"><br>
      <sub>Vehicle: attitude, GPS, trends and per-cell battery.</sub>
    </td>
    <td width="50%">
      <img src=".github/assets/tui/link.webp" alt="Link tab" width="100%"><br>
      <sub>Link: radio state, signal, loss and bitrate, plus the LoRa lane and its beacons.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src=".github/assets/tui/params.webp" alt="Params tab" width="100%"><br>
      <sub>Params: browse by group, stage edits against metadata, then write.</sub>
    </td>
    <td width="50%">
      <img src=".github/assets/tui/extensions.webp" alt="Extensions tab" width="100%"><br>
      <sub>Extensions: install, enable, grant permissions and edit config.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src=".github/assets/tui/logs.webp" alt="Logs tab" width="100%"><br>
      <sub>Logs: live, filtered by level and service.</sub>
    </td>
    <td width="50%">
      <img src=".github/assets/tui/system.webp" alt="System tab" width="100%"><br>
      <sub>System: services, peripherals, hardware check and agent update.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src=".github/assets/tui/palette.webp" alt="Command palette" width="100%"><br>
      <sub>The command palette jumps straight to a page or setting.</sub>
    </td>
    <td width="50%">
      <img src=".github/assets/tui/ground.webp" alt="Ground tab" width="100%"><br>
      <sub>Ground profile: GNSS and RTK base survey, gamepads, Bluetooth and the display.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src=".github/assets/tui/theme-light.webp" alt="Light theme" width="100%"><br>
      <sub>The light theme.</sub>
    </td>
    <td width="50%">
      <img src=".github/assets/tui/theme-nvg.webp" alt="Night-vision theme" width="100%"><br>
      <sub>The night-vision theme.</sub>
    </td>
  </tr>
</table>

## Ground station front panel

In its ground-station profile the agent drives a small front-panel screen and buttons, so you can check and set up a ground node in the field without a laptop. The pages cover the drone, the ground stations attached to the node, the radio link, the network and the system, with a full dashboard on larger panels and mesh pages for neighbours, picking the node's role and joining a mesh.

<table>
  <tr>
    <td width="33%"><img src=".github/assets/display/drone.webp" alt="Drone page" width="100%"><br><sub>The drone: mode, battery, satellites.</sub></td>
    <td width="33%"><img src=".github/assets/display/gcs.webp" alt="Ground stations page" width="100%"><br><sub>Ground stations attached to the node.</sub></td>
    <td width="33%"><img src=".github/assets/display/link.webp" alt="Link page" width="100%"><br><sub>Radio link: signal, rate, error correction.</sub></td>
  </tr>
  <tr>
    <td width="33%"><img src=".github/assets/display/net.webp" alt="Network page" width="100%"><br><sub>Network: access point and uplink.</sub></td>
    <td width="33%"><img src=".github/assets/display/system.webp" alt="System page" width="100%"><br><sub>System: CPU, memory, uptime.</sub></td>
    <td width="33%"><img src=".github/assets/display/dashboard.webp" alt="Dashboard page" width="100%"><br><sub>The full dashboard on a larger panel.</sub></td>
  </tr>
  <tr>
    <td width="33%"><img src=".github/assets/display/neighbors.webp" alt="Mesh neighbours page" width="100%"><br><sub>Mesh neighbours and link quality.</sub></td>
    <td width="33%"><img src=".github/assets/display/role-picker.webp" alt="Role picker" width="100%"><br><sub>Role picker: direct, relay or receiver.</sub></td>
    <td width="33%"><img src=".github/assets/display/join-scan.webp" alt="Join mesh scan" width="100%"><br><sub>Join scan: find a mesh and join it.</sub></td>
  </tr>
</table>

## What it lets you do

- **Turn a companion computer into a connected drone with one command.** A single installer flashes nothing, builds nothing on the device, and leaves a paired, video-streaming, telemetry-flowing aircraft.
- **Pair over your own network, no account.** Mission Control finds the agent on the LAN and pairs it with one click. No account, no pairing code.
- **Fly the FC from a browser.** Arm, change modes, fly guided, and upload missions. The agent routes MAVLink to WebSocket, TCP, and UDP at the same time, so several ground stations can connect at once.
- **Watch HD video over radio or the internet.** The video pipeline drives RTSP, WebRTC (WHEP), and a long-range WFB-ng radio link, and plays back in the browser.
- **Reach the drone from anywhere.** Put the node on your own Tailscale tailnet from any of its screens, and Mission Control reaches it at an HTTPS address with no port forwarding.
- **Sign your MAVLink.** Transparent pass-through for MAVLink v2 signing, with one-shot flight-controller enrollment. Key material stays in the ground station, never on the agent.
- **Run the same agent on the ground.** A ground-station profile (no flight controller, an OLED and buttons, a WFB-ng adapter) turns a small board into the receiving end of the radio link.
- **Build distributed receive.** Two or three ground nodes form a self-healing mesh so you keep the link in obstructed areas.
- **Extend it without forking it.** Install signed plugins that add drivers, behaviors, AI models, and ground-station hardware support.

## Set up from Mission Control

Pair the agent with [ADOS Mission Control](https://github.com/altnautica/ADOSMissionControlGCS) and the drone opens there as one node: the flight controller and the companion computer side by side. From that one panel you set up the FC and edit every parameter (the agent carries the MAVLink, also through a ground station's radio relay), and you configure the agent itself: services and their health, peripherals, battery, the radio link, Wi-Fi, cellular and MAVLink routing and signing, cameras and perception, swarm, remote access, security, and the extensions installed on the drone. Extensions add their own pages to the same panel.

## Smart and autonomous features

- **Onboard vision.** The vision engine shares each camera through a frame bus, runs detection through pluggable inference backends (including NPU sidecars on boards that have one) and tracks a subject you designate.
- **Follow-Me** (extension). Click a subject in the live video and the agent keeps a fixed standoff from it with guided setpoints. A lock-state safety gate stops commanding the moment the track goes uncertain, and it never re-locks onto a different subject on its own.
- **Navigation** (extension). GPS-denied navigation from downward optical flow, plus a pose from stereo visual-inertial odometry, LiDAR odometry or planar LiDAR SLAM, and a live occupancy map. A Rust estimator pairs frames with IMU samples and sends flow and pose messages that the flight controller fuses into its own estimator.
- **3D capture** (Capture and Reconstruct extensions). Capture records keyframes tagged with the Navigation or flight-controller pose and streams them to a paired compute node over the LAN or your tailnet, with status also carried over the radio link through a ground station. Reconstruct runs on that node and builds a Gaussian splat, point cloud, mesh and occupancy grid that you view in Mission Control.
- **Perception offload.** The agent decides whether perception runs onboard, on a compute node or split between them, so a board without an NPU can still use detection. A freshness gate marks stale or link-lost results so a control loop holds instead of acting on them.
- **Swarm.** Agents share a small beacon at 2 Hz, and an onboard swarm layer turns it into separation, flocking and formation setpoints at 10 Hz. Each drone broadcasts which layer is in control (hard separation, operator, formation, flocking or hold).
- **AI clients.** [ADOS MCP](https://github.com/altnautica/ADOS-MCP) lets an AI client read, administer and, when you allow it, fly the drone through the agent, under scopes and a safety gate.

Build on them through extensions and the SDK.

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/vision-dark.webp">
        <img src=".github/assets/scenes/vision-light.webp" alt="Onboard detection" width="100%">
      </picture><br>
      <sub>Onboard vision: detection and tracking on the drone.</sub>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/swarm-dark.webp">
        <img src=".github/assets/scenes/swarm-light.webp" alt="Swarm" width="100%">
      </picture><br>
      <sub>Swarm: separation, flocking and formations from a shared beacon.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/atlas-dark.webp">
        <img src=".github/assets/scenes/atlas-light.webp" alt="World model" width="100%">
      </picture><br>
      <sub>3D capture: a reconstruction built from posed keyframes.</sub>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/workstation-dark.webp">
        <img src=".github/assets/scenes/workstation-light.webp" alt="Compute node" width="100%">
      </picture><br>
      <sub>A compute node reconstructs world models and serves perception offload.</sub>
    </td>
  </tr>
</table>

## What you can build on it

ADOS is a platform, not a single-purpose product. These are uses it supports today:

- **Smart agriculture.** RTK corrections injected into the flight controller from a base station, survey missions from Mission Control, onboard detection, and payload drivers (sprayers, droppers) through the plugin SDK.
- **Indoor operations.** Optical-flow, visual-inertial or LiDAR SLAM positioning with Navigation, and indoor reconstructions from 3D capture.
- **Logistics in GPS-denied warehouses.** The same positioning sources, a warehouse reconstruction preset in Reconstruct, and perception offload to a nearby compute node.

The parts are open, so you can take them where you need them.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/survey-dark.webp">
    <img src=".github/assets/scenes/survey-light.webp" alt="A survey pattern over a field" width="100%">
  </picture><br>
  <sub>A survey pattern over a field, the starting point for agricultural work.</sub>
</p>

## Build on it

The agent is meant to be extended, not forked. An extension's agent half runs as a supervised Python or Rust process with the permissions it declared, and its Mission Control half adds panels on the ground. Start from [ADOS Extensions](https://github.com/altnautica/ADOSExtensions) and the [developer docs](https://docs.altnautica.com/developers/overview). Rust plugins use the [`ados-sdk`](https://docs.rs/ados-sdk) crate, Python driver plugins import `ados.sdk`, and the reusable libraries are published as [Rust crates](#rust-crates) you can use in your own projects. Pull requests are welcome; see [Contributing](#contributing).

## Where it fits

The Drone Agent is the onboard part of the ADOS ecosystem, and with its ground-station profile it is also the Ground Agent on the far end of the radio link. [Mission Control](https://github.com/altnautica/ADOSMissionControlGCS) and [Android GCS](https://github.com/altnautica/ADOSAndroidGCS) reach it over the LAN or your tailnet, [Extensions](https://github.com/altnautica/ADOSExtensions) run on it, and [ADOS MCP](https://github.com/altnautica/ADOS-MCP) gives AI clients scoped access to it.

---

## How ADOS fits together

```mermaid
flowchart LR
  subgraph air["On the drone"]
    FC["Flight controller<br/>ArduPilot · PX4 · Betaflight · iNav"]
    DA["ADOS Drone Agent"]
  end
  subgraph ground["On the ground"]
    GA["ADOS Ground Agent"]
    MC["ADOS Mission Control<br/>browser · desktop"]
    AG["ADOS Android GCS"]
    MCP["ADOS MCP<br/>AI clients"]
  end
  EXT["ADOS Extensions"]
  FC <-- MAVLink --> DA
  DA <-- "long-range radio link" --> GA
  MC <-- "LAN or Tailscale" --> DA
  MC <-- LAN --> GA
  AG <-- "LAN or Tailscale" --> DA
  MCP <-- "LAN or Tailscale" --> DA
  EXT -. "agent plugins" .-> DA
  EXT -. "GCS panels" .-> MC
```

ADOS Ground Agent is the Drone Agent running its ground-station profile.

<!-- ados-family:repos -->
| Repo | Runs on | What it does | Link |
|---|---|---|---|
| ADOS Mission Control | Browser, desktop (Electron) | Ground control station: FC setup, mission planning, flight, 3D simulation, fleet | [ADOSMissionControlGCS](https://github.com/altnautica/ADOSMissionControlGCS) |
| ADOS Drone Agent | Companion computer on the drone, or a ground node | Onboard agent: MAVLink routing, HD video, long-range radio link, plugins, remote control | [ADOSDroneAgent](https://github.com/altnautica/ADOSDroneAgent) |
| ADOS Android GCS | Android phones and tablets | Native ground control app for agents on the LAN or your tailnet, and direct flight controllers | [ADOSAndroidGCS](https://github.com/altnautica/ADOSAndroidGCS) |
| ADOS Extensions | Drone Agent and Mission Control | First-party signed plugins, each with an agent half and a GCS half | [ADOSExtensions](https://github.com/altnautica/ADOSExtensions) |
| ADOS MCP | Your machine | Model Context Protocol server that lets AI clients operate ADOS drones under scopes and a safety gate | [ADOS-MCP](https://github.com/altnautica/ADOS-MCP) |
| Documentation | docs.altnautica.com | Public docs for every ADOS product | [Documentation](https://github.com/altnautica/Documentation) |
<!-- /ados-family:repos -->

---

## Why Rust

The flight-critical paths are native Rust: the process supervisor that drives systemd, the MAVLink router, the video pipeline, the WFB-ng radio control, the on-device vision host, and the HTTP control surface on `:8080`. That choice buys three things you can feel:

- **Predictable, low-overhead control and telemetry.** No garbage-collector pauses on the path between the flight controller and the ground.
- **A small memory and CPU footprint.** The native services idle in tens of megabytes, which leaves headroom for video encode and vision on modest boards.
- **A path to a zero-Python headless profile.** On the smallest boards the agent can run the Rust core alone (MAVLink, camera, radio, control), which drops the Python interpreter and most of the memory floor with it.

Python stays where it earns its place: AI and vision inference, the Python plugin runner, hardware bring-up, and the setup webapp. A few mature C programs are supervised rather than rewritten (the RTL8812EU driver, `wfb_tx` and `wfb_rx`, `ffmpeg`, and `mediamtx`). systemd remains the process manager; the Rust supervisor orchestrates the units, it does not replace systemd.

---

## Architecture at a glance

The agent sits between the flight controller and every ground client; the diagram in [How ADOS fits together](#how-ados-fits-together) shows where it lives in the system. On the device itself:

- **`ados-control`**, a native Rust HTTP front, owns port `:8080`. It serves the control, telemetry, pairing, parameter, fleet, plugin, video and ground-station routes natively, and reverse-proxies a small Python feature service on an internal socket for AI and vision inference, the setup webapp and peripherals.
- **Rust core services** (systemd units): supervisor, MAVLink router, video, WFB-ng radio, vision host, plugin host, and ground-station receive and uplink.
- **Supervised C programs**: the RTL8812EU driver, `wfb_tx` and `wfb_rx`, `ffmpeg` and `mediamtx`.
- **Python feature service**: AI and vision inference, the Python plugin runner, HAL bootstrap and the setup webapp.

On a device the agent installs as a set of systemd services plus a Python virtualenv, both placed by the prebuilt Rust installer. Routes read FC status, telemetry, video, radio, and parameter state through named accessors, so the control surface stays independent of service internals.

---

## Supported hardware

The agent auto-detects the board on boot and scales features to the resources it finds. 23 board profiles ship in [`src/ados/hal/boards/`](src/ados/hal/boards/); any ARM64 or x86_64 Linux board with a serial port and systemd should work through a generic profile.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/board-stack-dark.webp">
    <img src=".github/assets/scenes/board-stack-light.webp" alt="A companion computer stack" width="100%">
  </picture><br>
  <sub>The companion computer: the agent's home on the drone.</sub>
</p>

| Board | SoC | Profile file |
|---|---|---|
| BeagleBoard.org BeagleY-AI | TI AM67A (J722S) | `beagley-ai.yaml` |
| Raspberry Pi Compute Module 3 | BCM2837 | `cm3.yaml` |
| Raspberry Pi CM4 | BCM2711 | `cm4.yaml` |
| Raspberry Pi CM5 | BCM2712 | `cm5.yaml` |
| Radxa Cubie A7S | Allwinner A733 | `cubie-a7s.yaml` |
| Radxa Cubie A7Z | Allwinner A733 | `cubie-a7z.yaml` |
| Radxa Dragon Q6A | Qualcomm QCS6490 | `dragon-q6a.yaml` |
| generic-arm64 | Any | `generic-arm64.yaml` |
| generic-x86_64 | Any | `generic-x86_64.yaml` |
| NVIDIA Jetson Nano | Tegra X1 | `jetson-nano.yaml` |
| NVIDIA Jetson Orin Nano | Tegra Orin | `jetson-orin-nano.yaml` |
| Orange Pi 5 | RK3588S | `orange-pi-5.yaml` |
| D-Robotics RDK X3 | Horizon Sunrise X3 | `rdk-x3.yaml` |
| Radxa CM3 (RK3566) | RK3566 | `rk3566.yaml` |
| Rockchip RK3576 (Reference) | RK3576 | `rk3576.yaml` |
| Radxa CM4 (RK3588S2) | RK3588S2 | `rk3588s2.yaml` |
| Radxa ROCK 5B+ (RK3588) | RK3588 | `rock-5b-plus.yaml` |
| Radxa ROCK 5C Lite (RK3582) | RK3582 | `rock-5c-lite.yaml` |
| Raspberry Pi 3 | BCM2837 | `rpi3.yaml` |
| Raspberry Pi 4B | BCM2711 | `rpi4b.yaml` |
| Raspberry Pi 5 | BCM2712 | `rpi5.yaml` |
| Rockchip RV1126B | RV1126B | `rv1126b.yaml` |
| Raspberry Pi Zero 2 W | BCM2710A1 | `zero2w.yaml` |

The same codebase also runs the ground-station profile (no flight controller, an OLED or SPI LCD with buttons, and a WFB-ng adapter); a hardware fingerprint at boot picks the profile.

**Mesh role hardware.** A single ground node (`direct` role) needs one RTL8812EU USB WiFi adapter for WFB-ng. Relay and receiver nodes add a second USB WiFi dongle that carries the batman-adv mesh traffic between nodes. Any adapter with a Linux driver that supports 802.11s or IBSS mode works for the mesh carrier.

---

## Rust crates

The reusable libraries under `crates/` are published on crates.io under `MIT OR Apache-2.0` (`ados-sensorhub` is MIT). The full index, with versioning rules, is [crates/README.md](crates/README.md).

<!-- ados-family:crates -->
**Platform (versioned with the ADOS Drone Agent)**

| Crate | What it does | Docs |
|---|---|---|
| [`ados-protocol`](https://crates.io/crates/ados-protocol) | Wire contracts of the ADOS Drone Agent: IPC framing, plugin RPC envelope, capability tokens and the vision frame bus. | [docs.rs](https://docs.rs/ados-protocol) |
| [`ados-sdk`](https://crates.io/crates/ados-sdk) | Write Rust plugins for the ADOS Drone Agent: IPC client, plugin context, driver traits and lifecycle runner. | [docs.rs](https://docs.rs/ados-sdk) |
| [`ados-vision`](https://crates.io/crates/ados-vision) | Single-object visual tracker: Kalman motion model, appearance re-identification and YOLOv8 head decoding. | [docs.rs](https://docs.rs/ados-vision) |
| [`ados-gpio`](https://crates.io/crates/ados-gpio) | Drive status buzzers and LEDs on Linux GPIO lines, with bounded software-PWM beep patterns. | [docs.rs](https://docs.rs/ados-gpio) |
| [`ados-hal-probe`](https://crates.io/crates/ados-hal-probe) | Find out what a board's hardware can really do by probing it, plus bundled board profiles. | [docs.rs](https://docs.rs/ados-hal-probe) |

**Standalone**

| Crate | What it does | Docs |
|---|---|---|
| [`ados-sensorhub`](https://crates.io/crates/ados-sensorhub) | Sensor hub wire protocol: COBS framing, CRC-16 and fixed-layout IMU, baro, mag and GNSS packets. no_std. | [docs.rs](https://docs.rs/ados-sensorhub) |
| [`ados-offload`](https://crates.io/crates/ados-offload) | Choose where perception runs (onboard, offloaded or hybrid) and hold the vehicle when results go stale. | [docs.rs](https://docs.rs/ados-offload) |
| [`ados-macpin`](https://crates.io/crates/ados-macpin) | Stable MAC addresses for Linux network adapters that randomize theirs every boot. | [docs.rs](https://docs.rs/ados-macpin) |
| [`ados-lora`](https://crates.io/crates/ados-lora) | LoRa transmit governor with cited regional band plans, duty cycle, dwell time and airtime accounting. | [docs.rs](https://docs.rs/ados-lora) |
| [`ados-crsf-codec`](https://crates.io/crates/ados-crsf-codec) | no_std CRSF / ExpressLRS codec for RC channels, telemetry and parameter frames. | [docs.rs](https://docs.rs/ados-crsf-codec) |
| [`ados-positioning`](https://crates.io/crates/ados-positioning) | Split mixed UBX, NMEA and RTCM3 GNSS streams, configure u-blox receivers and run an RTK base survey-in. | [docs.rs](https://docs.rs/ados-positioning) |
| [`ados-rtcm`](https://crates.io/crates/ados-rtcm) | RTCM3 framing, CRC-24Q and MAVLink GPS_RTCM_DATA fragmentation for RTK corrections. | [docs.rs](https://docs.rs/ados-rtcm) |
| [`ados-clock`](https://crates.io/crates/ados-clock) | Map remote clocks onto the host clock: least-squares and envelope fits, TIMESYNC and a chrony sink. | [docs.rs](https://docs.rs/ados-clock) |
| [`ados-swarm`](https://crates.io/crates/ados-swarm) | Swarm control laws: separation, flocking, formations, CBBA task allocation and a point-mass simulator. | [docs.rs](https://docs.rs/ados-swarm) |
| [`ados-mavlink-tunnel`](https://crates.io/crates/ados-mavlink-tunnel) | Send large messages over MAVLink TUNNEL frames with chunking and bounded reassembly. | [docs.rs](https://docs.rs/ados-mavlink-tunnel) |
| [`ados-display-driver`](https://crates.io/crates/ados-display-driver) | Small-display output on Linux: SSD1306/SH1106 OLED over I2C, pixel packers and a framebuffer writer. | [docs.rs](https://docs.rs/ados-display-driver) |
| [`ados-hmi`](https://crates.io/crates/ados-hmi) | Front-panel input: touchscreen calibration and gestures, button presses and rotary encoders. | [docs.rs](https://docs.rs/ados-hmi) |
| [`ados-term`](https://crates.io/crates/ados-term) | Full-screen terminal toolkit for installers and deploy wizards: theme, frame compositor, tty backends, step-progress renderers and a streaming command runner. | [docs.rs](https://docs.rs/ados-term) |
<!-- /ados-family:crates -->

---

## CLI Reference

The public everyday CLI is intentionally small. Run `ados --help` for the current command list.

| Command | Description |
|---------|-------------|
| `ados` | Open the terminal console, or plain status when not attached to a TTY |
| `ados status` | Print setup, MAVLink, video, network, remote-access, and service status |
| `ados status --json` | Print the full setup facade payload for scripts |
| `ados fleet invite` | On a ground station, write the join file that lets drones join by themselves |
| `ados fleet list` | Show every drone of the fleet and how it is connected |
| `ados video list` | Show what each drone streams; `ados video focus <drone>` gets full quality |
| `ados doctor` | Check this node and print how to fix what is wrong |
| `ados update` | Update the agent to the latest version (re-runs the installer upgrade) |
| `ados update --check-only` | Report the current and latest version without installing |
| `ados uninstall` | Remove the agent from the system |
| `ados uninstall --purge --yes` | Remove services, package files, and config without prompts |

Grouped subcommands cover the deeper surfaces: `ados plugin` (install and manage plugins), `ados logs` (query the on-device black-box log store), `ados network`, `ados radio`, and `ados profile`. Use the setup webapp or the Mission Control node panel for configuration, ground-station pairing, video, network, and remote access.

---

## REST API

Served by the native Rust front (`ados-control`) on `:8080`. Control, telemetry, plugin and WHEP video routes are native; AI/vision, setup, and peripheral routes are proxied to the Python feature service. Full reference at [docs.altnautica.com](https://docs.altnautica.com).

| Endpoint | Method | Description |
|----------|--------|-------------|
| `/api/v1/setup/status` | GET | Universal setup, access URL, MAVLink, video, network, and remote-access status |
| `/api/v1/setup/remote-access/cloudflare` | POST | Install a Cloudflare Tunnel token or install command |
| `/api/status` | GET | Agent status, uptime, FC state |
| `/api/telemetry` | GET | Attitude, GPS, battery snapshot |
| `/api/params` | GET | Read cached FC parameters |
| `/api/command` | POST | Send a MAVLink command to the FC |
| `/api/commands` | GET | List supported command names |
| `/api/config` | GET / PUT | Read or update agent config |
| `/api/services` | GET | Running services and status |
| `/api/video` | GET / POST | Video pipeline status and control |
| `/api/plugins` | GET / POST / DELETE | Plugin install, list, enable, disable, remove, info |
| `/api/fleet/*` | GET | Fleet enrollment and peer status |
| `/api/peripherals` | GET | Connected sensors and hardware |
| `/api/pairing/*` | GET / POST | GCS pairing management |
| `/api/mavlink/signing/*` | GET / POST | Signing capability detection and one-shot FC enrollment |
| `/api/system` | GET / POST | System info, reboot, shutdown |
| `/api/v1/ground-station/*` | GET / PUT / POST / DELETE | Ground-station profile only. Role, mesh, pairing, WFB-ng relay/receiver, uplinks, physical UI |

```bash
# Get current telemetry
curl http://localhost:8080/api/telemetry

# Arm the drone
curl -X POST http://localhost:8080/api/command \
  -H "Content-Type: application/json" \
  -d '{"command": "arm"}'
```

---

## Connectivity

ADOS is local-first. The primary path between Mission Control and the agent is your own network.

**Local pairing (default).** Mission Control reaches the agent over the LAN by hostname or IP. The apiKey is stored in the browser; nothing goes through a hosted service.

**Remote access over Tailscale.** From the dashboard, the HDMI screen, the TUI or `ados remote tailscale`, the agent installs Tailscale, logs the node in to your tailnet and publishes it at `https://<node>.<tailnet>.ts.net`. Mission Control connects to that address from anywhere. A Cloudflare tunnel remains available as an alternative.

**Long-range radio link.** The drone-to-ground data link is WFB-ng on 5.8 GHz, with forward error correction, for video and telemetry without any internet. It auto-binds to the ground station on first boot.

**LoRa beacon lane.** A low-duty LoRa lane carries position beacons, short status reports and text, never video or control. Every frame passes a regional governor (band plan, duty cycle, dwell time and power) before it reaches the radio.

<table>
  <tr>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/lora-dark.webp">
        <img src=".github/assets/scenes/lora-light.webp" alt="LoRa beacons" width="100%">
      </picture><br>
      <sub>LoRa beacons between the drone and ground nodes.</sub>
    </td>
    <td width="50%">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset=".github/assets/scenes/relay-dark.webp">
        <img src=".github/assets/scenes/relay-light.webp" alt="Relayed link" width="100%">
      </picture><br>
      <sub>The drone's link relayed through a ground node to the operator.</sub>
    </td>
  </tr>
</table>

**Remote access (optional).** The agent is local-first: Mission Control reaches it directly over the LAN, the hotspot or USB. To reach it from another network, put the node on your own Tailscale tailnet from its Remote access settings and publish it over HTTPS on the tailnet, or use a Cloudflare tunnel.

| Config field | Default | Description |
|---|---|---|
| `remote_access.provider` | `none` | `none`, `tailscale`, or `cloudflare` |
| `remote_access.cloudflare.enabled` | `false` | Run the Cloudflare tunnel with the stored token |

---

## Directory Structure

| Path | Contents |
|------|----------|
| `crates/` | Native Rust services (one crate per service) plus the shared protocol and SDK crates |
| `src/ados/` | Python runtime: feature service, HAL detection, plugins, SDK, ground-station managers |
| `data/` | systemd units, udev rules, overlays, and other deploy-time assets |
| `scripts/` | Installer bootstrap and helper scripts |
| `dashboard/` | Local web dashboard assets |
| `docs/` | Deployment, ground-station, and OEM documentation |
| `tests/` | Test suite |

---

## What's Working

| Feature | Status |
|---------|--------|
| Native Rust HTTP front (`ados-control` on `:8080`) | Working |
| Rust process supervisor (systemd orchestration) | Working |
| MAVLink router (serial to WS/TCP/UDP) | Working |
| Prebuilt Rust installer (fetch, verify, provision, configure) | Working |
| Minimal public CLI | Working |
| Demo mode (simulated telemetry) | Working |
| Hardware auto-detection (board profiles) | Working |
| Config system (Pydantic + YAML) | Working |
| Health monitoring (CPU, RAM, disk, temp) | Working |
| On-device black-box log store (`ados logs`) | Working |
| GCS pairing (local-first over LAN or a tailnet) | Working |
| MAVLink v2 signing pass-through | Working |
| Agent updates (`ados update`) | Working |
| Video pipeline (RTSP, WebRTC/WHEP, WFB-ng) | Working |
| WFB-ng long-range link (5.8 GHz, FEC, auto-bind) | Working |
| On-device vision host (frame bus, detectors) | Working |
| Plugin system (Python and Rust plugins) | Working |
| Ground-station distributed receive and local mesh | Working |
| Onboard swarm layer (beacon, separation, flocking, formations) | Working |
| Capture and Reconstruct extensions (3D capture, perception offload) | Working |

---

## Development

The Python runtime:

```bash
git clone https://github.com/altnautica/ADOSDroneAgent.git
cd ADOSDroneAgent
python -m venv .venv && source .venv/bin/activate
pip install -e ".[dev]"

pytest          # run tests
ruff check src/ # lint
ados --help     # inspect the public CLI
```

The native services live under `crates/` (a Cargo workspace):

```bash
cargo build     # build the Rust service crates
cargo test
```

On a device the installer fetches prebuilt Rust binaries, so deploying needs no Rust toolchain. You only need one to build the services from source.

See [AGENTS.md](AGENTS.md) for architecture notes and [CONTRIBUTING.md](CONTRIBUTING.md) for code style and PR guidelines.

---

## Community

- **[Discord](https://discord.gg/uxbvuD4d5q)** - Ask questions, share builds
- **[LinkedIn](https://www.linkedin.com/company/altnautica/)** - Follow company updates
- **[Email](mailto:team@altnautica.com)** - team@altnautica.com
- **[Issues](https://github.com/altnautica/ADOSDroneAgent/issues)** - Bug reports and discussions
- **[Website](https://altnautica.com)** - Company and product info

---

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for code style and PR guidelines, and [AGENTS.md](AGENTS.md) for architecture notes.

---

## License

[GPL-3.0-or-later](LICENSE). Copyright 2026 Altnautica. Free to use, modify, and distribute; modified versions you distribute must also be GPL-3.0-or-later. Library crates under `crates/` listed in [crates/README.md](crates/README.md) are MIT OR Apache-2.0.
