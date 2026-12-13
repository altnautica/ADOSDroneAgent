// The Settings tree's static knowledge, kept out of the components so the tree
// itself is pure rendering. Field metadata comes from the agent's config schema
// (`GET /api/config/schema`, flattened by `@ados/web-shared/config-schema`):
// each leaf's enum values, numeric bounds, `x-secret` (the config GET returns
// `***` for it, so the editor starts it empty and never writes the sentinel
// back) and `x-reboot` (a service reads it only at startup, so a change is
// flagged as reboot-pending rather than shown live). This file adds what the
// schema does not carry:
//
//   - the widget a leaf gets, from its JSON value plus its schema kind;
//   - READ_ONLY_PATHS  paths the config GET surfaces but the PUT cannot write;
//   - CURATED_GROUPS   the field grouping that leads the tree (the common set),
//                      with an "All settings" node exposing the whole raw dump.
//
// Anything not covered falls back to the JSON-type-inferred widget, so every
// field stays reachable and editable.

import {
  Cloud,
  Camera,
  Cpu,
  MonitorSmartphone,
  Network,
  Radio,
  Share2,
  SlidersHorizontal,
  UserCog,
  type LucideIcon,
} from "lucide-react";

import type { AgentConfig, ConfigValue } from "@/lib/types";
import { leafAt, type ConfigSchema } from "@ados/web-shared/config-schema.ts";

// ── path utilities ──────────────────────────────────────────────────────────

/** Read the value at a dot-path in the config dump, or `undefined` when any
 *  segment is missing (a curated leaf absent on this profile is skipped). */
export function getAtPath(
  config: AgentConfig | null,
  dotpath: string,
): ConfigValue | undefined {
  if (!config || !dotpath) return config ?? undefined;
  let node: ConfigValue = config;
  for (const seg of dotpath.split(".")) {
    if (node == null || typeof node !== "object" || Array.isArray(node)) {
      return undefined;
    }
    if (!(seg in node)) return undefined;
    node = (node as Record<string, ConfigValue>)[seg];
  }
  return node;
}

/** True for a plain object (a group that drills in), false for arrays/scalars. */
export function isGroup(v: ConfigValue | undefined): v is Record<string, ConfigValue> {
  return v != null && typeof v === "object" && !Array.isArray(v);
}

/** The kind of widget a leaf gets, from its JSON value and its schema kind. */
export type WidgetKind = "toggle" | "enum" | "number" | "text" | "list";

/** Resolve the widget kind for a leaf value at a path. */
export function widgetKind(schema: ConfigSchema | null, dotpath: string, value: ConfigValue | undefined): WidgetKind {
  if (Array.isArray(value)) return "list";
  if (typeof value === "boolean") return "toggle";
  if (leafAt(schema, dotpath)?.kind.type === "enum") return "enum";
  if (typeof value === "number") return "number";
  return "text"; // string | null (optional) | anything else
}

// ── acronyms + label prettifier ─────────────────────────────────────────────

const ACRONYMS: Record<string, string> = {
  wfb: "WFB", rssi: "RSSI", snr: "SNR", ip: "IP", ssid: "SSID", mcs: "MCS",
  fec: "FEC", api: "API", url: "URL", id: "ID", cpu: "CPU", ram: "RAM",
  ui: "UI", tls: "TLS", cors: "CORS", apn: "APN", mdns: "mDNS", dbm: "dBm",
  ghz: "GHz", mhz: "MHz", iso: "ISO", gcs: "GCS", npu: "NPU", fps: "FPS",
  kbps: "kbps", hmac: "HMAC", mqtt: "MQTT", usb: "USB", os: "OS", lcd: "LCD",
  hdmi: "HDMI", oled: "OLED", dns: "DNS", dhcp: "DHCP", nat: "NAT", sei: "SEI",
  vbus: "VBUS", gs: "GS", fc: "FC", rtp: "RTP", rest: "REST", ados: "ADOS",
  wifi: "WiFi", mavlink: "MAVLink", ttl: "TTL", ipc: "IPC", ttyl: "TTL",
  bat: "bat", psk: "PSK",
};

/** A config key segment → a human label ("wfb" → "WFB", "reg_domain" →
 *  "Reg Domain", "ground_station" → "Ground Station"). */
export function prettify(segment: string): string {
  return segment
    .split(/[_-]/)
    .filter(Boolean)
    .map((w) => ACRONYMS[w.toLowerCase()] ?? w.charAt(0).toUpperCase() + w.slice(1))
    .join(" ");
}

/** A dot-path → a readable trail ("network.regulatory" → "Network › Regulatory"). */
export function prettyTrail(dotpath: string): string {
  return dotpath.split(".").map(prettify).join(" › ");
}

// ── read-only paths (surfaced by the config GET but not writable via PUT) ─────
//
// `agent.board_override` is injected into the GET response from the
// /etc/ados/board_override file — it is NOT a field on the Pydantic config, so a
// `PUT /api/config agent.board_override` returns "Key not found". The tree shows
// it but never offers an edit that is guaranteed to fail.

export const READ_ONLY_PATHS: ReadonlySet<string> = new Set(["agent.board_override"]);

export function isReadOnly(dotpath: string): boolean {
  return READ_ONLY_PATHS.has(dotpath);
}

/** A short right-hand display of a leaf value for a settings row; a secret
 *  never shows its value (the read returns the redaction sentinel). */
export function formatDisplayValue(secret: boolean, value: ConfigValue | undefined): string {
  if (secret) return "•••• hidden";
  if (value === undefined) return "—";
  if (value === null) return "unset";
  if (typeof value === "boolean") return value ? "on" : "off";
  if (typeof value === "number") return String(value);
  if (Array.isArray(value)) return `${value.length} item${value.length === 1 ? "" : "s"}`;
  if (typeof value === "string") return value === "" ? "—" : value;
  return String(value);
}

// ── curated groups (the common set leads; "All settings" holds the long tail) ─

export interface CuratedGroup {
  /** Group id, addressed as `~<id>`. */
  id: string;
  label: string;
  icon: LucideIcon;
  description: string;
  /** Ordered dot-paths — each a scalar leaf (editor) or a nested object (drill).
   *  A path absent on the current profile's config is skipped at render time. */
  paths: string[];
}

export const CURATED_GROUPS: CuratedGroup[] = [
  {
    id: "profile",
    label: "Profile & Role",
    icon: UserCog,
    description: "Identity, profile, distributed-RX role",
    paths: [
      "agent.name",
      "agent.profile",
      "agent.tier",
      "agent.board_override",
      "ground_station.role",
      "ground_station.cloud_uplink",
    ],
  },
  {
    id: "network",
    label: "Network & Uplink",
    icon: Network,
    description: "Regulatory posture, WiFi, cellular, sharing",
    paths: [
      "network.regulatory.mode",
      "network.regulatory.region",
      "network.wifi_client",
      "network.hotspot",
      "network.cellular",
      "ground_station.share_uplink",
      "network.mac_pin",
      "network.wifi_selfheal",
    ],
  },
  {
    id: "wfb",
    label: "Radio (WFB)",
    icon: Radio,
    description: "Channel, region, power, FEC, hopping",
    paths: [
      "video.wfb.channel",
      "video.wfb.band",
      "video.wfb.reg_domain",
      "video.wfb.tx_power_dbm",
      "video.wfb.tx_power_max_dbm",
      "video.wfb.mcs_index",
      "video.wfb.wfb_link_preset",
      "video.wfb.topology",
      "video.wfb.auto_channel_enabled",
      "video.wfb.auto_hop_enabled",
      "video.wfb.adaptive_bitrate_enabled",
      "video.wfb.auto_pair_enabled",
      "video.wfb.sei_latency",
      "video.wfb.role",
      "video.wfb.relay",
    ],
  },
  {
    id: "mesh",
    label: "Mesh",
    icon: Share2,
    description: "batman-adv carrier, relay + receiver roles",
    paths: [
      "ground_station.mesh.carrier",
      "ground_station.mesh.channel",
      "ground_station.mesh.raw_channel",
      "ground_station.mesh.share_pct",
      "ground_station.mesh.mesh_id",
      "ground_station.mesh.bat_iface",
      "ground_station.wfb_relay",
      "ground_station.wfb_receiver",
    ],
  },
  {
    id: "display",
    label: "Display & Kiosk",
    icon: MonitorSmartphone,
    description: "Display path, HDMI kiosk, theme, buttons",
    paths: [
      "ground_station.display.type",
      "ground_station.kiosk.enabled",
      "ground_station.kiosk.target_url",
      "ground_station.kiosk.resolution",
      "ground_station.kiosk.minimal_layer",
      "ui.theme",
      "ground_station.ui",
    ],
  },
  {
    id: "cloud",
    label: "Cloud",
    icon: Cloud,
    description: "Cloud posture, self-hosted, pairing beacon",
    paths: [
      "server.mode",
      "server.cloud",
      "server.self_hosted",
      "pairing.beacon_enabled",
      "pairing.convex_url",
      "remote_access.provider",
      "remote_access.cloudflare",
    ],
  },
  {
    id: "vision",
    label: "Vision",
    icon: Cpu,
    description: "Detection engine, backend, confidence",
    paths: [
      "vision.enabled",
      "vision.backend",
      "vision.confidence_threshold",
      "vision.whole_frame_conf",
    ],
  },
  {
    id: "camera",
    label: "Camera & Recording",
    icon: Camera,
    description: "Encode format, resolution, recording",
    paths: [
      "video.camera.source",
      "video.camera.codec",
      "video.camera.width",
      "video.camera.height",
      "video.camera.fps",
      "video.camera.bitrate_kbps",
      "video.camera.rotation",
      "video.camera.hflip",
      "video.camera.vflip",
      "video.recording.enabled",
      "video.recording.max_duration_minutes",
      "video.lcd_fps_cap",
      "video.prefer_hw_encoder",
      ],
  },
  {
    id: "system",
    label: "System & Advanced",
    icon: SlidersHorizontal,
    description: "Logging, MAVLink, API, discovery",
    paths: [
      "logging.level",
      "logging.max_size_mb",
      "api.rest.port",
      "api.mission_control_url",
      "mavlink.source",
      "mavlink.baud_rate",
      "mavlink.system_id",
      "mavlink.ws_proxy_enforce_auth",
      "discovery.mdns_enabled",
      "pairing.beacon_interval",
    ],
  },
];

export function curatedGroupById(id: string): CuratedGroup | undefined {
  return CURATED_GROUPS.find((g) => g.id === id);
}
