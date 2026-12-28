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
//   - `isReadOnly`     paths the config GET surfaces but the PUT cannot write;
//   - the curated groups that lead the tree (the common set), with an "All
//     settings" node exposing the whole raw dump.
//
// Anything not covered falls back to the JSON-type-inferred widget, so every
// field stays reachable and editable.

import {
  Camera,
  Cpu,
  MonitorSmartphone,
  Network,
  Radio,
  Share2,
  SlidersHorizontal,
  UserCog,
  Waypoints,
  type LucideIcon,
} from "lucide-react";

import type { AgentConfig, ConfigValue } from "@/lib/types";
import { leafAt, type ConfigSchema } from "@ados/web-shared/config-schema.ts";
import i18n from "@ados/web-shared/i18n.ts";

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
  const kind = leafAt(schema, dotpath)?.kind.type;
  // An optional on/off key that is not set yet is still an on/off key.
  if (typeof value === "boolean" || (value == null && kind === "bool")) return "toggle";
  if (kind === "enum") return "enum";
  if (typeof value === "number") return "number";
  return "text"; // string | null (optional) | anything else
}

// ── read-only paths (surfaced by the config GET but not writable via PUT) ─────
//
// `agent.board_override` is injected into the GET response from the
// /etc/ados/board_override file — it is NOT a field on the Pydantic config, so a
// `PUT /api/config agent.board_override` returns "Key not found". The tree shows
// it but never offers an edit that is guaranteed to fail. The fleet router is set
// as one, by its own route, and a write of a single field of it is refused.

const FLEET_ROUTER = "network.fleet_router.";
const BOARD_OVERRIDE = "agent.board_override";

export function isReadOnly(dotpath: string): boolean {
  return dotpath === BOARD_OVERRIDE || dotpath.startsWith(FLEET_ROUTER);
}

/** Whether a read-only path left empty means the node finds the value itself. */
export function emptyIsAutomatic(dotpath: string): boolean {
  return dotpath === BOARD_OVERRIDE || dotpath === `${FLEET_ROUTER}interface`;
}

/** A leaf value in words; a secret never shows its value (the read returns the
 *  redaction sentinel). */
export function formatDisplayValue(secret: boolean, value: ConfigValue | undefined): string {
  if (secret) return i18n.t("cockpit.settingsSections.leaf.hidden");
  if (value === undefined) return i18n.t("common.dash");
  if (value === null) return i18n.t("cockpit.settingsSections.leaf.unset");
  if (typeof value === "boolean") return i18n.t(`cockpit.settingsSections.leaf.${value ? "on" : "off"}`);
  return value === "" ? i18n.t("cockpit.settingsSections.leaf.empty") : String(value);
}

// ── curated groups (the common set leads; "All settings" holds the long tail) ─

export type CuratedGroupId = "profile" | "network" | "wfb" | "mesh" | "display" | "remoteAccess" | "vision" | "camera" | "system";

export interface CuratedGroup {
  /** Group id, addressed as `~<id>`; its words are
   *  `cockpit.settingsSections.group.<id>`. */
  id: CuratedGroupId;
  icon: LucideIcon;
  /** Ordered dot-paths — each a scalar leaf (editor) or a nested object (drill).
   *  A path absent on the current profile's config is skipped at render time. */
  paths: readonly string[];
  /** Only a ground station runs what these settings configure. */
  groundOnly?: true;
}

const CURATED_GROUPS: readonly CuratedGroup[] = [
  {
    id: "profile",
    icon: UserCog,
    paths: [
      "agent.name",
      "agent.profile",
      "agent.board_override",
      "ground_station.role",
      "ground_station.cloud_uplink",
    ],
  },
  {
    id: "network",
    icon: Network,
    paths: [
      "network.regulatory.mode",
      "network.regulatory.region",
      "network.hotspot",
      "ground_station.share_uplink",
      "network.mac_pin",
      "network.wifi_selfheal",
    ],
  },
  {
    id: "wfb",
    icon: Radio,
    paths: [
      "video.wfb.channel",
      "video.wfb.band",
      "video.wfb.reg_domain",
      "video.wfb.tx_power_dbm",
      "video.wfb.tx_power_max_dbm",
      "video.wfb.mcs_index",
      "video.wfb.wfb_link_preset",
      "video.wfb.topology",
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
    icon: Share2,
    groundOnly: true,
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
    icon: MonitorSmartphone,
    groundOnly: true,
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
    id: "remoteAccess",
    icon: Waypoints,
    paths: ["remote_access.provider", "remote_access.cloudflare"],
  },
  {
    id: "vision",
    icon: Cpu,
    paths: ["vision.enabled", "vision.backend", "vision.confidence_threshold", "vision.whole_frame_conf"],
  },
  {
    id: "camera",
    icon: Camera,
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
    ],
  },
  {
    id: "system",
    icon: SlidersHorizontal,
    paths: [
      "logging.level",
      "api.mission_control_url",
      "mavlink.source",
      "mavlink.baud_rate",
      "mavlink.system_id",
      "mavlink.ws_proxy_enforce_auth",
      "discovery.mdns_enabled",
    ],
  },
];

/** The fields of a group this node has and uses: a drone's config carries the
 *  ground station's block too, and nothing on a drone reads it. */
export function groupPaths(group: CuratedGroup, config: AgentConfig, profile: string | null): string[] {
  const drone = profile === "drone";
  if (drone && group.groundOnly) return [];
  return group.paths.filter((p) => !(drone && p.startsWith("ground_station.")) && getAtPath(config, p) !== undefined);
}

/** The groups with a field to show on this node. */
export function curatedGroups(config: AgentConfig, profile: string | null): CuratedGroup[] {
  return CURATED_GROUPS.filter((g) => groupPaths(g, config, profile).length > 0);
}

export function curatedGroupById(id: string): CuratedGroup | undefined {
  return CURATED_GROUPS.find((g) => g.id === id);
}
