// Readable names for config keys no settings page has named: `tx_power_dbm` as
// "TX power (dBm)". The same words Mission Control uses for the same keys.

/** Parts of a key that are written their own way in a sentence. */
const WORDS: Readonly<Record<string, string>> = {
  api: "API", apn: "APN", cors: "CORS", crsf: "CRSF", csi: "CSI", dhcp: "DHCP", dns: "DNS", fc: "FC", fec: "FEC",
  fps: "FPS", gnss: "GNSS", gpio: "GPIO", hdmi: "HDMI", hmac: "HMAC", i2c: "I2C", id: "ID", imu: "IMU", ip: "IP",
  lan: "LAN", lora: "LoRa", mac: "MAC", mavlink: "MAVLink", mcp: "MCP", mcs: "MCS", mdns: "mDNS", nic: "NIC",
  oled: "OLED", pps: "PPS", rc: "RC", rssi: "RSSI", rtcm: "RTCM", rx: "RX", sei: "SEI", ssid: "SSID", tx: "TX",
  ui: "UI", url: "URL", urls: "URLs", usb: "USB", wfb: "WFB", whep: "WHEP", wifi: "Wi-Fi", ws: "WebSocket",
  ados: "ADOS", agl: "AGL", cca: "CCA", dfs: "DFS", e22: "E22", erp: "ERP",
  // Short forms, written out.
  addr: "address", alt: "altitude", bw: "bandwidth", conf: "confidence", cr: "coding rate", dir: "folder",
  dist: "distance", dur: "duration", frac: "fraction", freq: "frequency", fw: "fixed wing",
  hflip: "flip horizontally", iface: "interface", lat: "latitude", lon: "longitude", mgmt: "management",
  odr: "output rate", pos: "position", ppps: "per-port power", pwr: "power", ref: "reference", reg: "regulatory",
  reid: "re-identification", selfheal: "self-heal", sf: "spreading factor", shm: "shared memory",
  vflip: "flip vertically",
};

/** Units a key ends in, as they are shown. */
const UNITS: Readonly<Record<string, string>> = {
  m: "m", s: "s", ms: "ms", us: "µs", ns: "ns", hz: "Hz", khz: "kHz", mhz: "MHz", dbm: "dBm", db: "dB", dbi: "dBi",
  mb: "MB", gib: "GiB", mv: "mV", deg: "°", cdeg: "0.01°", percent: "%", pct: "%", kbps: "kbps", mps: "m/s",
  mps2: "m/s²", seconds: "s", minutes: "min", days: "days", a: "A", ohm: "Ω", mw: "mW", dc: "0.1 °C",
};

const own = (table: Readonly<Record<string, string>>, key: string | undefined) =>
  key !== undefined && Object.hasOwn(table, key) ? table[key] : null;

/** `voltage_drop_mv_per_s` as "Voltage drop (mV/s)". */
export function configLabel(token: string): string {
  const parts = token.split(/[_-]/).filter(Boolean);
  const unitAt = (i: number) => (i > 0 ? own(UNITS, parts[i]) : null);
  const end = parts.length;
  const over = parts[end - 2] === "per" ? unitAt(end - 3) : null;
  const last = unitAt(end - 1);
  const rate = over !== null && last !== null;
  const unit = rate ? `${over}/${last}` : last;
  const named = parts.slice(0, end - (rate ? 3 : unit === null ? 0 : 1));
  const words = named.map((p) => own(WORDS, p) ?? p).join(" ").replace("mission control", "Mission Control");
  // A name with its own capitals (mDNS) keeps its first letter.
  const kept = /[A-Z]/.test(own(WORDS, parts[0]) ?? "");
  const first = kept ? words : words.charAt(0).toUpperCase() + words.slice(1);
  return unit === null ? first : `${first} (${unit})`;
}

/** The label of the last part of a dotted key. */
export function configLeafLabel(key: string): string {
  return configLabel(key.slice(key.lastIndexOf(".") + 1));
}

/** Leaf names that say nothing without the block they sit in. */
const BARE: Readonly<Record<string, true>> = {
  enabled: true, level: true, mode: true, name: true, profile: true, region: true, role: true, source: true, type: true,
};

/** The label of a key shown away from its block: `video.recording.enabled` as
 *  "Recording enabled". */
export function configKeyLabel(key: string): string {
  const parts = key.split(".");
  const leaf = parts[parts.length - 1];
  const parent = parts[parts.length - 2];
  return parent !== undefined && Object.hasOwn(BARE, leaf) ? configLabel(`${parent}_${leaf}`) : configLabel(leaf);
}

/** A dotted key as a readable trail: "Network › Regulatory". */
export function configPath(key: string): string {
  return key.split(".").map(configLabel).join(" › ");
}
