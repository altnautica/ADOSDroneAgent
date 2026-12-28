#!/usr/bin/env bash
# ADOS Drone Agent — Factory Reset
# Wipes config, device identity, certs, the flight log database, the saved Wi-Fi
# networks and the Tailscale login. Agent will re-enter setup mode on next boot.
set -euo pipefail

[ "$(id -u)" -eq 0 ] || { echo "factory-reset must run as root" >&2; exit 1; }

CONFIG_DIR="/etc/ados"

echo "=== ADOS Drone Agent — Factory Reset ==="
echo "This will remove every standing credential and the previous owner's data:"
echo "  - Pairing state / API key   ($CONFIG_DIR/pairing.json)"
echo "  - Dashboard PIN             ($CONFIG_DIR/dashboard-pin.json)"
echo "  - MCP token                 ($CONFIG_DIR/mcp-token.json)"
echo "  - Setup / tunnel secrets    ($CONFIG_DIR/secrets/)"
echo "  - Access point passphrase   ($CONFIG_DIR/ap-passphrase)"
echo "  - Fleet router passphrase   ($CONFIG_DIR/fleet-router-passphrase)"
echo "  - MAVLink signing key       ($CONFIG_DIR/mavlink-signing.key)"
echo "  - Mesh key and identity     ($CONFIG_DIR/mesh/)"
echo "  - Radio keypair             ($CONFIG_DIR/wfb/, /etc/drone.key, /etc/gs.key)"
echo "  - TLS certificates          ($CONFIG_DIR/certs/)"
echo "  - Configuration             ($CONFIG_DIR/config.yaml)"
echo "  - Device identity           ($CONFIG_DIR/device-id)"
echo "  - Log files                 (/var/log/ados/)"
echo "  - Flight log database       (/var/ados/logd/)"
echo "  - Tailscale login           (this device leaves its tailnet)"
echo "  - Saved Wi-Fi networks      (every one, with its password)"
echo ""
echo "If you are connected over Wi-Fi or Tailscale, this session ends when they"
echo "go. The reset still finishes; reconnect by cable or the setup access point."
echo ""
echo "Kept: $CONFIG_DIR/profile.conf — which profile and channel this box"
echo "runs. It holds no secret, and without it a later bare upgrade can"
echo "reprofile the box."
echo ""

if [ "${1:-}" != "--force" ]; then
    read -p "Continue? [y/N] " confirm
    if [ "$confirm" != "y" ] && [ "$confirm" != "Y" ]; then
        echo "Aborted."
        exit 0
    fi
fi

# Stop the agent as a whole first, supervisor included, so nothing restarts what
# is stopped next, then
# every unit outside that group, so no service rewrites a credential while it is
# wiped.
systemctl stop ados.target 2>/dev/null || true
systemctl stop 'ados-*.service' 2>/dev/null || true

# The last two steps can end the session this runs in; finish anyway.
trap '' HUP

# Wipe. This list is mirrored by FACTORY_RESET_FILES / FACTORY_RESET_DIRS in
# `src/ados/core/paths.py`, and a test asserts the two agree — the reset paths
# diverged in the first place because each carried its own copy.
#
# Credentials first, so an interrupted run has already destroyed the things
# that grant access rather than only the things that identify the box.
rm -f "$CONFIG_DIR/pairing.json"
rm -f "$CONFIG_DIR/dashboard-pin.json"
rm -f "$CONFIG_DIR/mcp-token.json"
rm -f "$CONFIG_DIR/ap-passphrase"
rm -f "$CONFIG_DIR/fleet-router-passphrase"
rm -f "$CONFIG_DIR/mavlink-signing.key"
rm -rf "$CONFIG_DIR/secrets/"
rm -rf "$CONFIG_DIR/wfb/"
# The ground-station mesh key, identity, role and revocations.
rm -rf "$CONFIG_DIR/mesh/"
# The bind's shared radio keys, which also seed the swarm-bus fleet key and the
# presence-beacon key.
rm -f /etc/drone.key
rm -f /etc/gs.key
# The fleet over a hotspot: a ground station's drones with their keys and its
# live invite, and a drone's join file, registered key and membership.
rm -f /var/lib/ados/fleet.json
rm -f /var/lib/ados/fleet-invite.json
rm -f "$CONFIG_DIR/fleet-join.json"
rm -f "$CONFIG_DIR/fleet-join.key"
rm -f "$CONFIG_DIR/fleet-membership.json"
rm -rf "$CONFIG_DIR/certs/"
rm -f /var/lib/ados/setup-complete

# Configuration and identity.
rm -f "$CONFIG_DIR/device-id"
rm -f "$CONFIG_DIR/config.yaml"
rm -rf /var/log/ados/*
# The services are stopped, so nothing holds the database open.
rm -rf /var/ados/logd/*

# What the previous owner leaves outside the agent's own files. Each step is
# bounded, and one that fails is named at the end without stopping the rest. The
# network the operator may be connected over goes last.
STEP_SECONDS=20
failed=""

if command -v tailscale >/dev/null 2>&1; then
    timeout "$STEP_SECONDS" tailscale logout >/dev/null 2>&1 || failed="Tailscale login"
fi

forget_networks() {
    local saved uuid kind ids=()
    saved="$(timeout "$STEP_SECONDS" nmcli -t -f UUID,TYPE connection show)" || return 1
    while IFS=: read -r uuid kind; do
        [ "$kind" = "802-11-wireless" ] && ids+=(uuid "$uuid")
    done <<<"$saved"
    [ "${#ids[@]}" -eq 0 ] && return 0
    timeout "$STEP_SECONDS" nmcli connection delete "${ids[@]}" >/dev/null
}
if command -v nmcli >/dev/null 2>&1; then
    forget_networks 2>/dev/null || failed="${failed:+$failed, }saved Wi-Fi networks"
fi

if [ -n "$failed" ]; then
    echo "Factory reset finished, but these were NOT cleared: $failed" >&2
    exit 1
fi
echo "Factory reset complete. Reboot to enter setup mode."
echo "  sudo reboot"
