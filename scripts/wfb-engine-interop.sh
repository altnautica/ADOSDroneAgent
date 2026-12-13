#!/usr/bin/env bash
# Interoperability check between the Rust link engine (ados-wfb-engine) and
# the wfb-ng binaries built from vendor/wfb-ng, over two mac80211_hwsim
# radios in monitor mode. Linux, root.
#
# Direction 1: wfb_tx -> engine rx.   Direction 2: engine tx -> wfb_rx.
# Planes: video (8/12, port 0), control (1/2, port 1), aux (1/2, ports 2, 3).
# Each run sends numbered payloads over UDP and requires every payload back,
# byte for byte, in order.
#
# usage: sudo scripts/wfb-engine-interop.sh [payloads per plane]
# ENGINE_BIN=<path> uses a prebuilt wfb-engine-iface (for example a
# cross-built one) instead of building it with cargo here.
set -euo pipefail

count="${1:-500}"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
link_id=7669206
pids=()

cleanup() {
  for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  modprobe -r mac80211_hwsim 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

[[ $EUID -eq 0 ]] || { echo "run as root" >&2; exit 2; }
for tool in iw ip python3 make gcc; do
  command -v "$tool" >/dev/null || { echo "missing tool: $tool" >&2; exit 2; }
done

echo "== build"
# Build wfb-ng in a copy so the vendored tree stays clean.
cp -r "$root/vendor/wfb-ng" "$work/wfb-ng"
make -C "$work/wfb-ng" -s wfb_tx wfb_rx wfb_keygen >/dev/null
wfb_tx="$work/wfb-ng/wfb_tx"
wfb_rx="$work/wfb-ng/wfb_rx"
if [[ -n "${ENGINE_BIN:-}" ]]; then
  engine="$ENGINE_BIN"
else
  command -v cargo >/dev/null || { echo "missing tool: cargo (or set ENGINE_BIN)" >&2; exit 2; }
  ( cd "$root/crates" && cargo build -q --release -p ados-wfb-engine --bin wfb-engine-iface )
  engine="$root/crates/target/release/wfb-engine-iface"
fi
( cd "$work" && "$work/wfb-ng/wfb_keygen" >/dev/null )

echo "== radios"
modprobe -r mac80211_hwsim 2>/dev/null || true
modprobe mac80211_hwsim radios=2
sleep 1
mapfile -t ifs < <(for d in /sys/class/net/*; do
  [[ -e "$d/phy80211" && "$(readlink -f "$d/device/driver" 2>/dev/null)" == *hwsim* ]] && basename "$d"
done | sort)
[[ ${#ifs[@]} -ge 2 ]] || { echo "hwsim interfaces not found" >&2; exit 1; }
a="${ifs[0]}"; b="${ifs[1]}"
# Without a regulatory database hwsim stays on the world domain, where 5 GHz
# is no-IR and injected frames are dropped; 2.4 GHz channel 6 transmits.
for i in "$a" "$b"; do
  ip link set "$i" down
  iw dev "$i" set type monitor
  ip link set "$i" up
  iw dev "$i" set channel "${CHANNEL:-6}"
done

# send <port> <count>: numbered UDP payloads to 127.0.0.1:<port>.
send() {
  python3 - "$1" "$2" <<'PY'
import socket, sys, time
port, n = int(sys.argv[1]), int(sys.argv[2])
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
for i in range(n):
    s.sendto(i.to_bytes(4, "big") + bytes([i & 0xff]) * (200 + i % 1000), ("127.0.0.1", port))
    time.sleep(0.002)
PY
}

# collect <port> <count> <out>: write received payloads as one line each.
collect() {
  python3 - "$1" "$2" "$3" <<'PY' &
import socket, sys
port, n, out = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.bind(("127.0.0.1", port)); s.settimeout(8)
got = []
try:
    while len(got) < n:
        got.append(s.recv(65536).hex())
except socket.timeout:
    pass
open(out, "w").write("\n".join(got) + "\n")
PY
  pids+=("$!")
}

expected() {
  python3 - "$1" <<'PY'
import sys
n = int(sys.argv[1])
for i in range(n):
    print((i.to_bytes(4, "big") + bytes([i & 0xff]) * (200 + i % 1000)).hex())
PY
}

fail=0
check() {
  local name="$1" got="$2"
  if diff -q <(expected "$count") "$got" >/dev/null; then
    echo "PASS $name ($count payloads)"
  else
    echo "FAIL $name: $(wc -l <"$got") of $count payloads, first difference:"
    diff <(expected "$count") "$got" | head -3 || true
    fail=1
  fi
}

plane() {
  local name="$1" port="$2" k="$3" n="$4"
  echo "== $name (radio port $port, FEC $k/$n)"

  # Direction 1: wfb_tx on a -> engine rx on b.
  collect 5701 "$count" "$work/d1-$port"
  "$engine" rx "$b" "$work/gs.key" "$link_id" "$port" 127.0.0.1:5701 2>/dev/null &
  pids+=("$!"); local erx=$!
  "$wfb_tx" -K "$work/drone.key" -k "$k" -n "$n" -T 50 -u 5601 -p "$port" -i "$link_id" "$a" >/dev/null 2>&1 &
  pids+=("$!"); local wtx=$!
  sleep 1
  send 5601 "$count"
  sleep 2
  kill "$erx" "$wtx" 2>/dev/null || true
  wait 2>/dev/null || true
  check "$name wfb_tx -> engine" "$work/d1-$port"

  # Direction 2: engine tx on a -> wfb_rx on b.
  collect 5702 "$count" "$work/d2-$port"
  "$wfb_rx" -K "$work/gs.key" -p "$port" -i "$link_id" -c 127.0.0.1 -u 5702 "$b" >/dev/null 2>&1 &
  pids+=("$!"); local wrx=$!
  "$engine" tx "$a" "$work/drone.key" "$link_id" "$port" "$k" "$n" 5602 2>/dev/null &
  pids+=("$!"); local etx=$!
  sleep 1
  send 5602 "$count"
  sleep 2
  kill "$wrx" "$etx" 2>/dev/null || true
  wait 2>/dev/null || true
  check "$name engine -> wfb_rx" "$work/d2-$port"
}

plane video 0 8 12
plane control 1 1 2
plane aux2 2 1 2
plane aux3 3 1 2

exit "$fail"
